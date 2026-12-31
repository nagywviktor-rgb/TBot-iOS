use crate::engine::{search::task::CrawlResult, Shared};
pub async fn seedhub_page_html(
    _: &Shared,
    url: &str,
    timeout_ms: u64,
    click_tabs: bool,
) -> CrawlResult<String> {
    crate::web::render_page(url, timeout_ms, if click_tabs { "tabs" } else { "page" }).await
}
pub async fn seedhub_capture_link(_: &Shared, url: &str) -> CrawlResult<Option<String>> {
    let link = crate::web::render_page(url, 12000, "link").await?;
    Ok(link.starts_with("magnet:?").then_some(link))
}
