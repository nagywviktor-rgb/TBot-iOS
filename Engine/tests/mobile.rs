use tbot_mobile::mobile::{request, start};
#[test]
fn offline_library_and_boundaries() {
    let root = std::env::temp_dir().join(format!("mobile-test-{}", rand::random::<u64>()));
    start(root.to_str().unwrap()).unwrap();
    let v = request("/mobile/sources", "").unwrap();
    let names = v["sources"].as_array().unwrap();
    assert_eq!(names.len(), 11);
    assert!(names.iter().any(|n| n == "SeedHub"));
    assert!(names.iter().any(|n| n == "Mini4k"));
    assert!(!names.iter().any(|n| n.as_str().unwrap().contains("Sheet")));
    let rows = request("/api/torrents?query=&limit=10&enrich=0", "").unwrap();
    assert!(rows["items"].as_array().unwrap().is_empty());
    let fields = request("/api/source-credentials", "").unwrap();
    assert!(fields["sources"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["configured"] == false));
    for route in [
        "/api/discovery/title/movie/0",
        "/api/discovery/title/tv/1/extra",
        "/api/discovery/title/person/42",
        "/api/discovery/likes",
        "/api/release-check/batch",
    ] {
        assert_eq!(request(route, "").unwrap_err(), "Unknown operation");
    }
    assert_eq!(
        request("/api/discovery/feed", "{}").unwrap_err(),
        "Unknown operation"
    );
    assert!(request("/api/115/offline-tasks", "").unwrap()["tasks"].is_array());
    let check = request(
        "/api/release-check/batch",
        r#"{"titles":[{"id":42,"mediaType":"movie"},{"id":42,"mediaType":"tv"}]}"#,
    )
    .unwrap();
    assert_eq!(check["items"].as_array().unwrap().len(), 2);
    for (i, key) in ["movie:42", "tv:42"].iter().enumerate() {
        assert_eq!(check["items"][i]["key"], *key);
        assert!(check["items"][i]["status"].is_string());
        assert!(check["items"][i].get("tokenDigest").is_none());
    }
    assert!(request("/api/115/delete", "{}").is_err());
    assert!(request("/mobile/mini4k", r#"{"cookie":""}"#).is_err());
    assert!(request("/api/115/auth-status", "").is_err());
}
