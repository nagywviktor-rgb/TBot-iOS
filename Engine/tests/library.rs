use rusqlite::Connection;
use tbot_mobile::mobile::{request, start};

#[test]
fn cached_results_remain_available_without_accounts() {
    let root = std::env::temp_dir().join(format!("offline-catalog-{}", rand::random::<u64>()));
    start(root.to_str().unwrap()).unwrap();
    let connection = Connection::open(root.join("engine/torrents.db")).unwrap();
    for (i, source) in ["Mini4k", "SeedHub"].iter().enumerate() {
        let hash = format!("{:040x}", i + 1);
        connection.execute("INSERT INTO torrents(title,clean_title,source,magnet_link,info_hash,size_bytes,category) VALUES(?1,?2,?3,?4,?5,?6,'Movies')", rusqlite::params![format!("Example Movie 2025 {}p",if i==0 {2160}else{1080}),"Example Movie",source,format!("magnet:?xt=urn:btih:{hash}"),hash,1024*1024]).unwrap();
    }
    let query="/api/torrents?query=Example%20Movie&category=All&sortBy=size_bytes&order=DESC&allCached=1&enrich=0&source=";
    let all = request(&format!("{query}Mini4k%2CSeedHub"), "").unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let one = request(&format!("{query}SeedHub"), "").unwrap();
    assert_eq!(one["items"].as_array().unwrap().len(), 1);
    let row = &one["items"][0];
    assert_eq!(row["source"], "SeedHub");
    let result = request(&format!("/api/torrents/{}/resolve-magnet", row["id"]), "{}").unwrap();
    assert_eq!(result["torrent"]["magnet_link"], row["magnet_link"]);
}
