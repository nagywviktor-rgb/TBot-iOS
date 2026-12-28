use crate::engine::{
    search::task::{CrawlError, CrawlResult},
    Shared,
};
pub async fn seedhub_page_html(
    _: &Shared,
    url: &str,
    timeout_ms: u64,
    click_tabs: bool,
) -> CrawlResult<String> {
    crate::web::render(url, timeout_ms, if click_tabs { "tabs" } else { "page" })
        .await
        .map_err(CrawlError::new)
}
pub async fn seedhub_capture_link(_: &Shared, url: &str) -> CrawlResult<Option<String>> {
    let link = crate::web::render(url, 12000, "link")
        .await
        .map_err(CrawlError::new)?;
    Ok(link.starts_with("magnet:?").then_some(link))
}
