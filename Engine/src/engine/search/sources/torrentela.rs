use super::indexers::{
    self, category, clean, count, crawl_html, linked_pages, same_search, selector, text_of,
    HtmlConfig, HtmlGet, Page,
};
use super::runtime::{blocking, cancellation, normalize_row, parse_size, row_of, AdapterOpts};
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{encode_uri_component, json_num, Row};
use crate::engine::search::Log;
use crate::engine::shared;
use crate::engine::Shared;
use futures::future::{BoxFuture, FutureExt};
use once_cell::sync::Lazy;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Value};
use std::sync::Arc;

pub const SOURCE: &str = "Torrentela";
pub const BASE: &str = "https://torrentela.com";

pub fn parse_pending(value: &str) -> Option<String> {
    let m = crate::re!(
        r#"^pending:torrentela:(/torrent/[1-9][0-9]{0,11}/[^/\s?#"<>\\\x00-\x1f]{1,512}\.html)$"#
    )
    .captures(value)?;
    let path = m[1].to_string();
    let encoded = path.split('/').nth(3)?.strip_suffix(".html")?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        if encoded.as_bytes()[i] == b'%' {
            bytes.push(u8::from_str_radix(encoded.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            bytes.push(encoded.as_bytes()[i]);
            i += 1;
        }
    }

    let slug = match std::str::from_utf8(&bytes) {
        Ok(slug) => slug,
        Err(err) if err.error_len().is_none() => {
            std::str::from_utf8(&bytes[..err.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };

    if slug
        .chars()
        .any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return None;
    }
    Some(path)
}

pub fn pending_link(path: &str) -> CrawlResult<String> {
    let link = format!("pending:torrentela:{path}");
    if parse_pending(&link).is_none() {
        return Err(CrawlError::new(format!(
            "Invalid Torrentela release reference ({})",
            path.chars().take(600).collect::<String>()
        )));
    }
    Ok(link)
}

static ROWS: Lazy<Selector> = Lazy::new(|| selector("tr"));
static LINKS: Lazy<Selector> = Lazy::new(|| selector("a[href]"));
static KIND_LINKS: Lazy<Selector> =
    Lazy::new(|| selector(r#"a[href^="/television"],a[href^="/movies"]"#));
static MAGNETS: Lazy<Selector> = Lazy::new(|| selector(r#"a[href^="magnet:"]"#));
static SELECTS: Lazy<Selector> = Lazy::new(|| selector("select[name]"));
static OPTIONS: Lazy<Selector> = Lazy::new(|| selector("option[value]"));
static SELECTED: Lazy<Selector> = Lazy::new(|| selector("option[selected]"));

fn parse_sync(html: &str, url: &str) -> CrawlResult<(Page, Vec<(String, String)>)> {
    let doc = Html::parse_document(html);
    let current =
        url::Url::parse(url).map_err(|_| CrawlError::new(format!("Invalid URL: {url}")))?;
    let mut items = Vec::new();
    let mut meta = Vec::new();
    for row in doc.select(&ROWS) {
        let cells: Vec<ElementRef> = row
            .children()
            .filter_map(ElementRef::wrap)
            .filter(|e| e.value().name() == "td")
            .collect();
        let Some(first) = cells.first() else { continue };
        let name = first.select(&LINKS).find(|a| {
            current
                .join(a.value().attr("href").unwrap_or(""))
                .map(|link| {
                    link.origin() == current.origin()
                        && crate::re!(r"^/torrent/[0-9]+/[^/]+\.html$").is_match(link.path())
                })
                .unwrap_or(false)
        });
        let Some(name) = name else { continue };
        let title = clean(
            &name
                .value()
                .attr("title")
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| text_of(&name)),
        );
        let cell_text = |i: usize| cells.get(i).map(text_of).unwrap_or_default();
        let size_text = clean(&cell_text(2));
        let label: String = row.select(&KIND_LINKS).map(|e| text_of(&e)).collect();
        let mut item = row_of(json!({
            "title": title,
            "href": name.value().attr("href").unwrap_or(""),
            "size_text": size_text,
            "size_bytes": json_num(parse_size(Some(&json!(size_text)))),
            "seeders": count(&cell_text(3)),
            "leechers": count(&cell_text(4)),
        }));
        item.insert("category".into(), json!(category(&title, &label)));
        if let Some(magnet) = row
            .select(&MAGNETS)
            .next()
            .and_then(|a| a.value().attr("href"))
        {
            item.insert("magnet_link".into(), json!(magnet));
        }
        meta.push((cell_text(3), cell_text(4)));
        items.push(item);
    }
    let text = clean(&doc.root_element().text().collect::<String>());
    if items.is_empty()
        && !crate::re!(
            r"(?i)no (?:torrents|results)(?: were)? found|nothing found|(?-u:\b)0 torrents(?-u:\b)"
        )
        .is_match(&text)
    {
        return Err(CrawlError::new("unrecognized Torrentela search layout"));
    }
    let strip_page = |path: &str| {
        crate::re!(r"/[0-9]+\.html$")
            .replace(path, ".html")
            .into_owned()
    };
    let root_path = strip_page(current.path());
    let next = linked_pages(&doc, url, |next_url, _| {
        let matching_path = strip_page(next_url.path()) == root_path;
        let page = next_url
            .query_pairs()
            .find(|(k, _)| k == "page")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        matching_path
            && same_search(next_url, &current, &["page", "i"])
            && (crate::re!(r"/[0-9]+\.html$").is_match(next_url.path())
                || crate::re!(r"^[0-9]+$").is_match(&page))
    });

    let mut expansions = Vec::new();
    let mut capacity: Option<i64> = None;
    let mut large_page_confirmed = false;
    for select in doc.select(&SELECTS) {
        let name = select.value().attr("name").unwrap_or("").to_string();
        let mut label = match select.value().attr("id") {
            Some(id) => {
                let id = id.replace(['"', '\\'], "");
                Selector::parse(&format!(r#"label[for="{id}"]"#))
                    .map(|s| doc.select(&s).map(|e| text_of(&e)).collect::<String>())
                    .unwrap_or_default()
            }
            None => String::new(),
        };

        if let Some(wrapper) = select
            .ancestors()
            .filter_map(ElementRef::wrap)
            .find(|e| e.value().name() == "label")
        {
            for node in wrapper.descendants() {
                if let Some(text) = node.value().as_text() {
                    if !node
                        .ancestors()
                        .filter_map(ElementRef::wrap)
                        .any(|e| e.value().name() == "select")
                    {
                        label.push_str(text);
                    }
                }
            }
        }
        if !crate::re!(r"(?i)results|per.?page|limit").is_match(&format!("{name} {label}")) {
            continue;
        }
        let js_number = |s: &str| crate::engine::search::util::number(Some(&json!(s)));
        let values: Vec<i64> = select
            .select(&OPTIONS)
            .map(|o| js_number(o.value().attr("value").unwrap_or("")))
            .filter(|v| v.fract() == 0.0 && *v > 0.0 && *v <= 9007199254740991.0)
            .map(|v| v as i64)
            .collect();
        let largest = values.iter().copied().max().unwrap_or(0).max(0);
        let selected_attr = select
            .select(&SELECTED)
            .next()
            .and_then(|o| o.value().attr("value"))
            .map(str::to_string);
        let from_query = current
            .query_pairs()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty());
        let selected = match from_query.or(selected_attr.clone().filter(|v| !v.is_empty())) {
            Some(v) => js_number(&v),
            None => values.first().map(|v| *v as f64).unwrap_or(f64::NAN),
        };
        if !values.iter().any(|v| *v as f64 == selected) {
            continue;
        }
        let selected = selected as i64;
        if name == "i"
            && values.contains(&250)
            && selected_attr.as_deref().map(js_number) == Some(250.0)
        {
            large_page_confirmed = true;
        }
        capacity = Some(selected);
        if largest == 0 || largest <= selected {
            continue;
        }
        let mut more = current.clone();
        let pairs: Vec<(String, String)> = more
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();

        let mut set = false;
        let mut updated = Vec::new();
        for (k, v) in pairs {
            if k == name {
                if !set {
                    updated.push((k, largest.to_string()));
                    set = true;
                }
            } else {
                updated.push((k, v));
            }
        }
        if !set {
            updated.push((name.clone(), largest.to_string()));
        }
        more.query_pairs_mut().clear().extend_pairs(updated);
        expansions.push(indexers::Expansion {
            url: more.to_string(),
            capacity: selected,
            source_count: items.len(),
        });
    }
    let listing_limit = match capacity {
        Some(capacity)
            if next.is_empty()
                && expansions.is_empty()
                && capacity != 0
                && items.len() as i64 >= capacity =>
        {
            Some(format!(
                "Torrentela shows up to {capacity} results per search, most-seeded first."
            ))
        }
        _ => None,
    };
    // The source can omit its page-size selector on the final page.
    // Trust an explicit empty, a real last-page count, or a short page below
    // the smallest advertised page size. Never infer a full page from the URL.
    large_page_confirmed |= items.is_empty()
        || (next.is_empty()
            && expansions.is_empty()
            && (capacity.is_some_and(|n| items.len() < n as usize)
                || crate::re!(r"(?i)\b(?:of|total[: ]+)\s*([\d,]+)\s*(?:results|torrents)?\b")
                    .captures(&text)
                    .and_then(|c| c[1].replace(',', "").parse::<usize>().ok())
                    == Some(items.len())));
    Ok((
        Page {
            items,
            next,
            expansions,
            listing_limit,
            large_page_confirmed,
        },
        meta,
    ))
}

#[allow(clippy::result_large_err)]
pub async fn parse_torrentela_page(html: &str, url: &str) -> CrawlResult<Page> {
    let (html, url) = (html.to_owned(), url.to_owned());
    let page = blocking(move || {
        let (mut page, meta) = parse_sync(&html, &url)?;
        for (item, (seeds, leeches)) in page.items.iter_mut().zip(meta) {
            let value = shared::call_blocking(
                "result-activity.sourceMeta",
                json!([SOURCE, seeds, leeches]),
            )
            .unwrap_or(Value::Null);
            attach_activity(item, value);
        }
        Ok(page)
    })
    .await?;
    // A parsed listing is progress even before filtering or saving any rows.
    crate::engine::search::task::note_fetch_progress();
    Ok(page)
}

fn attach_activity(item: &mut Row, value: Value) {
    let category = item.shift_remove("category");
    let magnet = item.shift_remove("magnet_link");
    if !value.is_null() {
        item.insert("resource_meta".into(), value);
    }
    if let Some(c) = category {
        item.insert("category".into(), c);
    }
    if let Some(m) = magnet {
        item.insert("magnet_link".into(), m);
    }
}

fn first_page<'a>(
    base: String,
    query: String,
    opts: &'a AdapterOpts,
    get: &'a HtmlGet,
) -> BoxFuture<'a, CrawlResult<(String, Page)>> {
    async move {
        let url = format!(
            "{base}/all/torrents/{}.html",
            encode_uri_component(&crate::re!(r"\s+").replace_all(&query, "-").to_lowercase())
        );

        let preferred = format!("{url}?i=250");
        let attempt = match get.get(&preferred).await {
            Ok(html) => parse_torrentela_page(&html, &preferred).await,
            Err(e) => Err(e),
        };
        let backup = match attempt {
            // Real pagination is sufficient to continue from the populated page.
            Ok(page)
                if page.large_page_confirmed
                    || (!page.items.is_empty() && !page.next.is_empty()) =>
            {
                return Ok((preferred, page));
            }
            Ok(page) => Some(page),
            Err(err) => {
                cancellation(opts.signal.as_ref())?;

                if !matches!(err.status, Some(400 | 404 | 422))
                    && err.message != "unrecognized Torrentela search layout"
                {
                    return Err(err);
                }
                None
            }
        };
        cancellation(opts.signal.as_ref())?;
        let parsed = match get.get(&url).await {
            Ok(html) => parse_torrentela_page(&html, &url).await,
            Err(err) => Err(err),
        };
        let page = match (parsed, backup) {
            (Ok(page), Some(mut prior))
                if page.items.len() < prior.items.len() && page.next.is_empty() =>
            {
                prior.listing_limit =
                    Some("The alternate listing omitted previously verified results.".into());
                return Ok((preferred, prior));
            }
            (Ok(page), _) => page,
            (Err(err), Some(mut prior)) => {
                cancellation(opts.signal.as_ref())?;
                opts.budget.stop(&err);
                prior.listing_limit =
                    Some("Page 1 saved. The alternate listing was unavailable.".into());
                return Ok((preferred, prior));
            }
            (Err(err), None) => return Err(err),
        };
        Ok((url, page))
    }
    .boxed()
}

fn config() -> HtmlConfig {
    HtmlConfig {
        name: SOURCE,
        bases: vec![BASE.to_string()],
        cache_detail_identity: true,
        pending_link: Some(pending_link),
        first_page: Arc::new(first_page),
        parse_page: Arc::new(|html: String, url: String| {
            async move { parse_torrentela_page(&html, &url).await }.boxed()
        }),
    }
}

pub async fn fetch_torrentela_rows(
    engine: &Shared,
    keyword: &str,
    log: &Log,
    opts: &AdapterOpts,
) -> CrawlResult<Vec<Row>> {
    crawl_html(engine, &config(), keyword, log, opts).await
}

pub async fn resolve_torrentela_magnet(
    engine: &Shared,
    base: &str,
    link: &str,
    opts: &AdapterOpts,
) -> CrawlResult<Row> {
    let path = parse_pending(link)
        .ok_or_else(|| CrawlError::new("Invalid Torrentela release reference"))?;
    let get = HtmlGet::new(engine, SOURCE, opts);
    let mut value =
        indexers::resolve_detail_identity(SOURCE, &format!("{base}{path}"), &get, opts).await?;
    value.insert(
        "title".into(),
        json!(opts
            .title
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Torrentela release".into())),
    );
    let row = normalize_row(&value, Some(SOURCE))
        .await
        .ok_or_else(|| CrawlError::new("Torrentela release has no valid magnet"))?;
    Ok(row_of(
        json!({ "info_hash": row["info_hash"], "magnet_link": row["magnet_link"] }),
    ))
}

pub async fn resolve_magnet(
    engine: &Shared,
    link: &str,
    title: &str,
) -> CrawlResult<(String, String)> {
    let opts = AdapterOpts {
        title: Some(title.to_string()),
        ..Default::default()
    };
    let row = resolve_torrentela_magnet(engine, BASE, link, &opts).await?;
    Ok((
        row["info_hash"].as_str().unwrap_or("").to_string(),
        row["magnet_link"].as_str().unwrap_or("").to_string(),
    ))
}

#[cfg(test)]
mod listing_tests {
    use super::*;

    #[test]
    fn distinguish_listing_empty_and_blocked() {
        let url = "https://torrentela.com/all/torrents/test.html?i=250";
        let html = r#"<table><tr><td><a href="/torrent/1/test.html">Test</a></td>
            <td></td><td>1 GB</td><td>2</td><td>1</td></tr></table>
            <a href="/all/torrents/test/2.html?i=250">2</a>"#;
        let (page, _) = parse_sync(html, url).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next.len(), 1);
        assert!(parse_sync("No results found", url)
            .unwrap()
            .0
            .items
            .is_empty());
        assert!(parse_sync("Checking your browser", url).is_err());
    }
}
