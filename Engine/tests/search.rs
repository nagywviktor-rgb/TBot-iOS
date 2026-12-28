use tbot_mobile::mobile::{request, start};
#[test]
#[ignore = "contacts two external catalogues"]
fn public_catalogue_probe() {
    let root = std::env::temp_dir().join(format!("catalog-test-{}", rand::random::<u64>()));
    start(root.to_str().unwrap()).unwrap();
    let q = "query=Big%20Buck%20Bunny&category=All&sources=Mini4k%2CSeedHub&searchId=probe";
    request(&format!("/api/live-search?{q}"), "").unwrap();
    let state = request("/api/live-search/status?searchId=probe", "").unwrap();
    for (key, source) in state["sources"].as_object().unwrap() {
        println!(
            "{} {} {} {}",
            key, source["status"], source["observedResults"], source["error"]
        );
        assert_ne!(source["status"], "skipped");
    }
    let found=request(&format!("/api/torrents?{q}&source=Mini4k%2CSeedHub&limit=1000&allCached=1&enrich=0&order=DESC&sortBy=size_bytes"),"").unwrap();
    println!("rows {}", found["items"].as_array().unwrap().len());
    assert_eq!(state["completed"], true);
    assert!(
        state["sources"]
            .as_object()
            .unwrap()
            .values()
            .all(|s| s["status"] != "failed"),
        "source access failed"
    );
}
