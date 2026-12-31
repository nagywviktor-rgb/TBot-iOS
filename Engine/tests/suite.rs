use rusqlite::Connection;
use std::ffi::{CStr, CString};
use tbot_mobile::mobile::{tbot_call, tbot_free, tbot_start, Instance};

fn invoke(path: &str, body: &str) -> serde_json::Value {
    let path = CString::new(path).unwrap();
    let body = CString::new(body).unwrap();
    unsafe {
        let p = tbot_call(path.as_ptr(), body.as_ptr());
        assert!(!p.is_null());
        let data = CStr::from_ptr(p).to_bytes().to_vec();
        tbot_free(p);
        serde_json::from_slice(&data).unwrap()
    }
}

#[test]
fn saved_credentials_are_visible_and_validated() {
    let root = std::env::temp_dir().join(format!("bridge-test-{}", rand::random::<u64>()));
    let path = CString::new(root.to_str().unwrap()).unwrap();
    assert!(unsafe { tbot_start(path.as_ptr()) });
    let sentinel = format!("test-{}", rand::random::<u64>());
    let route = "/api/source-credentials";
    let save = serde_json::json!({"source":"guangya","values":{"clientID":sentinel}});
    let result = invoke(route, &save.to_string());
    assert_eq!(result["value"]["source"]["configured"], true);
    assert!(result.to_string().contains(&sentinel));
    let list = invoke(route, "");
    assert!(list.to_string().contains(&sentinel));
    let keep = invoke(route, r#"{"source":"guangya","values":{"clientID":null}}"#);
    assert_eq!(keep["value"]["source"]["configured"], true);
    assert!(keep.to_string().contains(&sentinel));
    let mut entry = serde_json::json!({"source":"alist","values":{
        "host":"https://example.invalid","username":"user","password":sentinel
    }});
    assert_eq!(
        invoke(route, &entry.to_string())["value"]["source"]["configured"],
        true
    );
    entry["values"]["password"] = serde_json::Value::Null;
    let unchanged = invoke(route, &entry.to_string());
    assert_eq!(unchanged["value"]["source"]["configured"], true);
    assert!(unchanged.to_string().contains(&sentinel));
    for (field, replacement) in [
        ("username", "other"),
        ("host", "https://other.invalid"),
        ("host", "http://example.invalid"),
    ] {
        let mut changed = entry.clone();
        changed["values"][field] = replacement.into();
        assert!(invoke(route, &changed.to_string())["error"].is_string());
        changed["values"]["password"] = sentinel.clone().into();
        assert!(invoke(route, &changed.to_string())["error"].is_string());
    }
    assert!(invoke(route, "").to_string().contains(&sentinel));
    entry["values"]["host"] = "http://example.invalid:5244".into();
    entry["values"]["password"] = sentinel.clone().into();
    assert!(invoke(route, &entry.to_string())["error"].is_string());
    entry["confirmPassword"] = true.into();
    let http = invoke(route, &entry.to_string());
    assert_eq!(http["value"]["source"]["configured"], true);
    assert!(http.to_string().contains(&sentinel));
    assert!(invoke(route, "")
        .to_string()
        .contains("http://example.invalid:5244"));
    let clear = invoke(route, r#"{"source":"guangya","values":{}}"#);
    assert_eq!(clear["value"]["source"]["configured"], false);
    assert!(invoke("/api/guangya/qr/token", "")["error"].is_string());
    assert!(invoke("/api/115/delete", "{}")["error"].is_string());
}

#[test]
fn cached_results_remain_available_without_accounts() {
    let root = std::env::temp_dir().join(format!("offline-catalog-{}", rand::random::<u64>()));
    let app = Instance::start(root.to_str().unwrap()).unwrap();
    let connection = Connection::open(root.join("engine/torrents.db")).unwrap();
    for (i, source) in ["Mini4k", "SeedHub"].iter().enumerate() {
        let hash = format!("{:040x}", i + 1);
        connection
            .execute(
                "INSERT INTO torrents(title,clean_title,source,magnet_link,info_hash,size_bytes,category) VALUES(?1,?2,?3,?4,?5,?6,'Movies')",
                rusqlite::params![
                    format!("Example Movie 2025 {}p", if i == 0 { 2160 } else { 1080 }),
                    "Example Movie",
                    source,
                    format!("magnet:?xt=urn:btih:{hash}"),
                    hash,
                    1024 * 1024
                ],
            )
            .unwrap();
    }
    let query = "/api/torrents?query=Example%20Movie&category=All&sortBy=size_bytes&order=DESC&allCached=1&enrich=0&source=";
    let all = app
        .request(&format!("{query}Mini4k%2CSeedHub"), "")
        .unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let one = app.request(&format!("{query}SeedHub"), "").unwrap();
    assert_eq!(one["items"].as_array().unwrap().len(), 1);
    let row = &one["items"][0];
    assert_eq!(row["source"], "SeedHub");
    let result = app
        .request(&format!("/api/torrents/{}/resolve-magnet", row["id"]), "{}")
        .unwrap();
    assert_eq!(result["torrent"]["magnet_link"], row["magnet_link"]);
}

#[test]
fn offline_library_and_boundaries() {
    let root = std::env::temp_dir().join(format!("mobile-test-{}", rand::random::<u64>()));
    let app = Instance::start(root.to_str().unwrap()).unwrap();
    let v = app.request("/mobile/sources", "").unwrap();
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
    let rows = app
        .request("/api/torrents?query=&limit=10&enrich=0", "")
        .unwrap();
    assert!(rows["items"].as_array().unwrap().is_empty());
    let fields = app.request("/api/source-credentials", "").unwrap();
    assert!(fields["sources"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["configured"] == false));
    assert!(!fields.to_string().to_lowercase().contains("filmparser"));
    assert!(app
        .request(
            "/api/source-credentials",
            r#"{"source":"filmparser","values":{}}"#
        )
        .is_err());
    app.request(
        "/api/live-search?searchId=missing-key&query=Example&category=All&sources=Torrent%20Claw%20%28VIP%29",
        "",
    )
    .unwrap();
    let status = app
        .request("/api/live-search/status?searchId=missing-key", "")
        .unwrap();
    assert_eq!(status["sources"]["Torrent Claw (VIP)"]["status"], "skipped");
    for route in [
        "/api/discovery/title/movie/0",
        "/api/discovery/title/tv/1/extra",
        "/api/discovery/title/person/42",
        "/api/discovery/likes",
        "/api/release-check/batch",
    ] {
        assert_eq!(app.request(route, "").unwrap_err(), "Unknown operation");
    }
    assert_eq!(
        app.request("/api/discovery/feed", "{}").unwrap_err(),
        "Unknown operation"
    );
    assert!(app.request("/api/115/offline-tasks", "").unwrap()["tasks"].is_array());
    let suggestions = app
        .request("/api/suggestions?q=Example&envelope=1", "")
        .unwrap();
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
        let error = app
            .request(route, "")
            .expect_err("a new library has no metadata account");
        assert_ne!(error, "Unknown operation", "{route}");
    }
    for invalid in [
        r#"{"titles":[]}"#,
        r#"{"titles":[{"mediaType":"movie","id":0}]}"#,
        r#"{"titles":[{"mediaType":"person","id":42}]}"#,
    ] {
        assert!(app.request("/api/release-check/batch", invalid).is_err());
    }
    assert_eq!(
        app.request("/api/115/poster-image?key=tv%2F42", "{}")
            .unwrap_err(),
        "Unknown operation"
    );
    let check = app
        .request(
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
            assert_eq!(app.request(&route, body).unwrap_err(), "Unknown operation");
        }
        // This test library has no signed-in accounts or network credentials.
        let stale = r#"{"id":"12","parentCid":"34","cloudSession":"stale","confirmed":true}"#;
        assert_ne!(app.request(&route, stale).unwrap_err(), "Unknown operation");
        let size = format!("/api/{provider}/folder-size?cid=12");
        assert_eq!(app.request(&size, "{}").unwrap_err(), "Unknown operation");
    }
    assert!(app.request("/mobile/mini4k", r#"{"cookie":""}"#).is_err());
    assert!(app.request("/api/115/auth-status", "").is_err());
}

#[test]
#[ignore = "contacts two external catalogues"]
fn public_catalogue_probe() {
    let root = std::env::temp_dir().join(format!("catalog-test-{}", rand::random::<u64>()));
    let app = Instance::start(root.to_str().unwrap()).unwrap();
    let q = "query=Big%20Buck%20Bunny&category=All&sources=Mini4k%2CSeedHub&searchId=probe";
    app.request(&format!("/api/live-search?{q}"), "").unwrap();
    let state = app
        .request("/api/live-search/status?searchId=probe", "")
        .unwrap();
    for (key, source) in state["sources"].as_object().unwrap() {
        println!(
            "{} {} {} {}",
            key, source["status"], source["observedResults"], source["error"]
        );
        assert_ne!(source["status"], "skipped");
    }
    let found = app
        .request(
            &format!(
                "/api/torrents?{q}&source=Mini4k%2CSeedHub&limit=1000&allCached=1&enrich=0&order=DESC&sortBy=size_bytes"
            ),
            "",
        )
        .unwrap();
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
