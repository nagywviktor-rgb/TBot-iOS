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
    assert!(request("/api/115/delete", "{}").is_err());
    assert!(request("/mobile/mini4k", r#"{"cookie":""}"#).is_err());
    assert!(request("/api/115/auth-status", "").is_err());
}
