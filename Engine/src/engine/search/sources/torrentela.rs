use super::indexers::{
    self, category, clean, count, linked_pages, same_search, selector, text_of, HtmlGet, Page,
};
use super::runtime::{blocking, cancellation, parse_size, row_of, AdapterOpts};
use crate::engine::search::task::{CrawlError, CrawlResult};
use crate::engine::search::util::{encode_uri_component, json_num};
use crate::engine::Shared;
use once_cell::sync::Lazy;
use scraper::{ElementRef, Html, Selector};
use serde_json::json;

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

// The same page can be advertised as /2.html, ?page=2 or a previous-page
// link with a fragment. A numeric title (e.g. 1984.html) is still page one.
fn page_address(url: &url::Url) -> (String, usize) {
    let path = url.path();
    let numbered = crate::re!(r"^(/all/torrents/[^/]+)/([0-9]+)\.html$").captures(path);
    let mut number = numbered.as_ref().and_then(|m| m[2].parse().ok());
    let root = numbered.map(|m| format!("{}.html", &m[1])).unwrap_or_else(|| path.into());
    if let Some((_, page)) = url.query_pairs().find(|(k, _)| k == "page") {
        number = page.parse().ok();
    }
    (root, number.unwrap_or(1))
}

pub(super) fn page_number(url: &str) -> usize {
    url::Url::parse(url).map(|u| page_address(&u).1).unwrap_or(1)
}

fn parse_sync(html: &str, url: &str) -> CrawlResult<Page> {
    let doc = Html::parse_document(html);
    let current =
        url::Url::parse(url).map_err(|_| CrawlError::new(format!("Invalid URL: {url}")))?;
    let mut items = Vec::new();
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
        let (seeds, peers) = (cell_text(3), cell_text(4));
        let mut item = row_of(json!({
            "title": title,
            "href": name.value().attr("href").unwrap_or(""),
            "size_text": size_text,
            "size_bytes": json_num(parse_size(Some(&json!(size_text)))),
            "seeders": count(&seeds),
            "leechers": count(&peers),
        }));
        super::runtime::attach_activity(&mut item, SOURCE, seeds.into(), peers.into());
        item.insert("category".into(), json!(category(&title, &label)));
        if let Some(magnet) = row
            .select(&MAGNETS)
            .next()
            .and_then(|a| a.value().attr("href"))
        {
            item.insert("magnet_link".into(), json!(magnet));
        }
        items.push(item);
    }
    // Both the empty state and the final-page count must come from the
    // document, not strings embedded in a script or an unused template.
    let mut body = String::new();
    for node in doc.root_element().descendants() {
        let Some(value) = node.value().as_text() else { continue };
        if !node.ancestors().filter_map(ElementRef::wrap).any(|e| {
            matches!(e.value().name(), "head" | "script" | "style" | "template")
        }) {
            body.push(' ');
            body.push_str(value);
        }
    }
    let text = clean(&body);
    if items.is_empty() {
        if !crate::re!(
            r"(?i)no (?:matching )?(?:torrents|results)(?: were)? found|nothing found|(?-u:\b)0 torrents(?-u:\b)"
        )
        .is_match(&text)
        {
            if super::runtime::is_challenge(html) {
                return Err(
                    CrawlError::new("Site verification challenge").code("TBOT_SOURCE_BLOCKED")
                );
            }
            return Err(CrawlError::new("unrecognized Torrentela search layout"));
        }
    }
    let (root_path, number) = page_address(&current);
    let mut next = linked_pages(&doc, url, |next_url, _| {
        let (root, target) = page_address(next_url);
        root == root_path && target > number
            && same_search(next_url, &current, &["page", "i", "limit", "per_page", "results"])
    });
    next.sort_by_key(|link| page_number(link));
    next.dedup_by_key(|link| page_number(link));

    let mut larger_url = None;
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
        if name != "i" && !crate::re!(r"(?i)results|per.?page|limit").is_match(&format!("{name} {label}")) {
            continue;
        }
        let js_number = |s: &str| crate::engine::search::util::number(Some(&json!(s)));
        let values: Vec<i64> = select
            .select(&OPTIONS)
            .map(|o| js_number(o.value().attr("value").unwrap_or("")))
            .filter(|v| v.fract() == 0.0 && *v > 0.0 && *v <= 9007199254740991.0)
            .map(|v| v as i64)
            .collect();
        let largest = values.iter().copied().filter(|&n| n <= 250).max().unwrap_or(0);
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
        let selected = match selected_attr.clone().filter(|v| !v.is_empty()).or(from_query) {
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
        if number != 1 || largest <= selected || (next.is_empty() && items.len() < selected as usize) {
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
        larger_url = Some(more.to_string());
        break;
    }
    let listing_limit = match capacity {
        Some(capacity)
            if next.is_empty()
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
            && larger_url.is_none()
            && (capacity.is_some_and(|n| items.len() < n as usize)
                || crate::re!(r"(?i)\b(?:of|total[: ]+)\s*([\d,]+)\s*(?:results|torrents)?\b")
                    .captures(&text)
                    .and_then(|c| c[1].replace(',', "").parse::<usize>().ok())
                    == Some(items.len())));
    Ok(Page {
        items,
        next,
        larger_url,
        listing_limit,
        large_page_confirmed,
        load_error: None,
    })
}

#[allow(clippy::result_large_err)]
pub async fn parse_torrentela_page(html: &str, url: &str) -> CrawlResult<Page> {
    let (html, url) = (html.to_owned(), url.to_owned());
    let page = blocking(move || parse_sync(&html, &url)).await?;
    // A parsed listing is progress even before filtering or saving any rows.
    crate::engine::search::task::note_fetch_progress();
    Ok(page)
}

pub(super) async fn first_page(
    query: &str,
    opts: &AdapterOpts,
    get: &HtmlGet,
) -> CrawlResult<(String, Page)> {
    let url = format!(
        "{BASE}/all/torrents/{}.html",
        encode_uri_component(&crate::re!(r"\s+").replace_all(query, "-").to_lowercase())
    );

    // WebKit should load the same page as Open Website. Follow the site's
    // pagination and advertised larger sizes only when more rows are possible.
    if crate::web::uses_session(SOURCE) {
        let html = get.get(&url).await?;
        let page = parse_torrentela_page(&html, &url).await?;
        return Ok((url, page));
    }
    let preferred = format!("{url}?i=250");
    let attempt = match get.get(&preferred).await {
        Ok(html) => parse_torrentela_page(&html, &preferred).await,
        Err(e) => Err(e),
    };
    let backup = match attempt {
        // Real pagination is sufficient to continue from the populated page.
        Ok(page)
            if page.large_page_confirmed || (!page.items.is_empty() && !page.next.is_empty()) =>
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
        (Ok(page), Some(prior))
            if page.items.len() < prior.items.len() && page.next.is_empty() =>
        {
            return Ok((preferred, prior));
        }
        (Ok(page), _) => page,
        (Err(err), Some(mut prior)) => {
            cancellation(opts.signal.as_ref())?;
            opts.budget.stop(&err);
            prior.load_error = Some(format!("search page unavailable ({})", err.message));
            return Ok((preferred, prior));
        }
        (Err(err), None) => return Err(err),
    };
    Ok((url, page))
}

pub async fn resolve_magnet(
    engine: &Shared,
    link: &str,
    title: &str,
) -> CrawlResult<(String, String)> {
    let path = parse_pending(link)
        .ok_or_else(|| CrawlError::new("Invalid Torrentela release reference"))?;
    let get = HtmlGet::new(engine, &AdapterOpts::default());
    let value = indexers::resolve_detail_identity(&format!("{BASE}{path}"), &get).await?;
    indexers::resolved_link(value, SOURCE, title).await
}

#[cfg(test)]
mod listing_tests {
    use super::*;

    #[test]
    fn ordinary_results_outweigh_script_markers_but_challenges_still_fail() {
        let url = "https://torrentela.com/all/torrents/class-of-1984.html";
        let script = "<script>const msg = 'verify you are human';</script>";
        let rows = r#"<table><tr><td><a href="/torrent/123/example.html">Class of 1984</a></td></tr></table>"#;
        let sizes = r#"<label>Per page<select name="i"><option value="25" selected>25</option><option value="250">250</option></select></label>"#;
        let page = parse_sync(&format!("{script}{rows}{sizes}"), url).unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.larger_url.is_none());
        let full = parse_sync(&format!("{}{sizes}", rows.repeat(25)), url).unwrap();
        assert_eq!(full.larger_url, Some(format!("{url}?i=250")));
        assert!(parse_sync(&format!("{script}<p>0 torrents</p>"), url)
            .unwrap()
            .items
            .is_empty());
        let check = "<title>Just a moment</title><script>const msg = '0 torrents';</script>";
        assert!(matches!(parse_sync(check, url), Err(e) if e.code_is("TBOT_SOURCE_BLOCKED")));
    }

    #[test]
    fn respects_advertised_sizes_and_only_follows_new_pages_of_this_search() {
        let url = "https://torrentela.com/all/torrents/1984.html";
        let html = r#"<table><tr><td><a href="/torrent/1/a.html">Test</a></td></tr></table>
            <select name="i"><option selected value="1">1</option>
            <option value="250">250</option><option value="500">500</option></select>
            <a href="/all/torrents/1984/2.html">2</a><a href="?page=2#again">2</a>
            <a href="/all/torrents/1984/1.html">1</a><a href="?page=3">3</a>
            <a href="https://other.invalid/all/torrents/1984/4.html">4</a>
            <a href="?lang=es&page=5">5</a><a href="/all/torrents/other/6.html">6</a>"#;
        let first = parse_sync(html, url).unwrap();
        assert_eq!(first.larger_url, Some(format!("{url}?i=250")));
        assert_eq!(first.next.len(), 2);
        let second = parse_sync(html, &first.next[0]).unwrap();
        assert_eq!(second.next.len(), 1);
        assert_eq!(page_number(&second.next[0]), 3);
        assert!(second.larger_url.is_none());
        let ignored = parse_sync(html.split("</select>").next().unwrap(), &format!("{url}?i=250")).unwrap();
        assert!(ignored.listing_limit.is_some());
    }

    #[test]
    fn distinguish_listing_empty_and_blocked() {
        let url = "https://torrentela.com/all/torrents/test.html?i=250";
        let html = r#"<table><tr><td><a href="/torrent/1/test.html">Test</a></td>
            <td></td><td>1 GB</td><td>2</td><td>1</td></tr></table>
            <a href="/all/torrents/test/2.html?i=250">2</a>"#;
        let page = parse_sync(html, url).unwrap();
        let meta: serde_json::Value =
            serde_json::from_str(page.items[0]["resource_meta"].as_str().unwrap()).unwrap();
        assert_eq!(meta["activity"]["source"], SOURCE);
        assert_eq!(meta["activity"]["total"], 3);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next.len(), 1);
        assert!(parse_sync("No results found", url)
            .unwrap()
            .items
            .is_empty());
        assert!(parse_sync("Checking your browser", url).is_err());
    }
}
