use tbot_mobile::mobile::{request, start};
#[test]
fn offline_library_and_boundaries() {
    let root = std::env::temp_dir().join(format!("mobile-test-{}", rand::random::<u64>()));
    start(root.to_str().unwrap()).unwrap();
    let v = request("/mobile/sources", "").unwrap();
    let names = v["sources"].as_array().unwrap();
    assert_eq!(
        v["sources"],
        serde_json::json!([
            "AList",
            "Knaben",
            "Mini4k",
            "BitSearch API",
            "BT4G",
            "LimeTorrents",
            "SeedHub",
            "Torrent Claw (VIP)",
            "WatchSoMuch",
            "Torrentela"
        ])
    );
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
    assert!(!fields.to_string().to_lowercase().contains("filmparser"));
    assert!(request(
        "/api/source-credentials",
        r#"{"source":"filmparser","values":{}}"#
    )
    .is_err());
    request("/api/live-search?searchId=missing-key&query=Example&category=All&sources=Torrent%20Claw%20%28VIP%29", "").unwrap();
    let status = request("/api/live-search/status?searchId=missing-key", "").unwrap();
    assert_eq!(status["sources"]["Torrent Claw (VIP)"]["status"], "skipped");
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
    let suggestions = request("/api/suggestions?q=Example&envelope=1", "").unwrap();
    assert_eq!(suggestions["degraded"], true);
    assert_eq!(suggestions["reason"], "not-configured");
    assert!(suggestions["results"].as_array().unwrap().is_empty());
    for route in [
        "/api/discovery/feed?media=all&sort=recommended&page=1",
        "/api/discovery/title/tv/42",
        "/api/discovery/title/movie/42",
        "/api/115/poster?name=",
        "/api/115/poster-image?key=movie%2F42",
        "/api/115/poster-image?key=invalid",
    ] {
        let error = request(route, "").expect_err("a new library has no metadata account");
        assert_ne!(error, "Unknown operation", "{route}");
    }
    for invalid in [
        r#"{"titles":[]}"#,
        r#"{"titles":[{"mediaType":"movie","id":0}]}"#,
        r#"{"titles":[{"mediaType":"person","id":42}]}"#,
    ] {
        assert!(request("/api/release-check/batch", invalid).is_err());
    }
    assert_eq!(
        request("/api/115/poster-image?key=tv%2F42", "{}").unwrap_err(),
        "Unknown operation"
    );
    let check = request(
        "/api/release-check/batch",
        r#"{"titles":[{"id":42,"mediaType":"movie"},{"id":42,"mediaType":"tv"},{"id":42,"mediaType":"movie"}]}"#,
    )
    .unwrap();
    assert_eq!(check["items"].as_array().unwrap().len(), 2);
    for (i, key) in ["movie:42", "tv:42"].iter().enumerate() {
        assert_eq!(check["items"][i]["key"], *key);
        assert!(matches!(
            check["items"][i]["status"].as_str(),
            Some("checking" | "incomplete")
        ));
        assert!(check["items"][i].get("tokenDigest").is_none());
    }
    for provider in ["115", "guangya"] {
        let route = format!("/api/{provider}/delete");
        for body in [
            "",
            "{}",
            r#"{"id":"12","parentCid":"34","confirmed":true}"#,
            r#"{"id":"12","parentCid":"34","cloudSession":"stale"}"#,
            r#"{"id":"0","parentCid":"34","cloudSession":"stale","confirmed":true}"#,
            r#"{"id":"12","parentCid":"12","cloudSession":"stale","confirmed":true}"#,
        ] {
            assert_eq!(request(&route, body).unwrap_err(), "Unknown operation");
        }
        // This test library has no signed-in accounts or network credentials.
        let stale = r#"{"id":"12","parentCid":"34","cloudSession":"stale","confirmed":true}"#;
        assert_ne!(request(&route, stale).unwrap_err(), "Unknown operation");
        let size = format!("/api/{provider}/folder-size?cid=12");
        assert_eq!(request(&size, "{}").unwrap_err(), "Unknown operation");
    }
    assert!(request("/mobile/mini4k", r#"{"cookie":""}"#).is_err());
    assert!(request("/api/115/auth-status", "").is_err());
}
