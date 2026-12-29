//! Local read-only search exercise. The Python runner supplies an isolated directory and WebKit.
use serde_json::{json, Value};
use std::{
    ffi::{CStr, CString},
    io::{self, BufRead},
    time::Duration,
};
use tbot_mobile::mobile::*;

fn main() {
    start(&std::env::var("LAB_ROOT").unwrap()).unwrap();
    for name in ["SeedHub", "LimeTorrents", "Torrentela"] {
        unsafe { tbot_web_use_session(CString::new(name).unwrap().as_ptr()) };
    }
    std::thread::spawn(|| loop {
        let ptr = tbot_web_next();
        if ptr.is_null() {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        unsafe {
            println!("LAB {}", CStr::from_ptr(ptr).to_str().unwrap());
            tbot_free(ptr);
        }
    });
    for line in io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        if let Some(id) = v["id"].as_u64() {
            if let Some(html) = v["html"].as_str() {
                unsafe {
                    tbot_web_finish(id, CString::new(html.replace('\0', "")).unwrap().as_ptr())
                }
            } else {
                tbot_web_fail(id, v["code"].as_i64().unwrap_or(-1) as i32)
            }
            continue;
        }
        std::thread::spawn(move || {
            let id = v["index"].as_u64().unwrap().to_string();
            let all = request("/mobile/sources", "").unwrap()["sources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(",");
            let sources = v["sources"].as_str().unwrap_or(&all);
            let pick = &v["pick"];
            let mut term = pick["title"].as_str().unwrap().to_string();
            if pick["mediaType"] == "movie" {
                term += &format!(" ({})", pick["year"].as_str().unwrap());
            }
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("searchId", &id)
                .append_pair("query", &term)
                .append_pair("pick", &pick.to_string())
                .append_pair("category", "All")
                .append_pair("sources", sources)
                .finish();
            let ok = request(&format!("/api/live-search?{query}"), "").is_ok();
            let state = request(&format!("/api/live-search/status?searchId={id}"), "").unwrap();
            let selected =
                url::form_urlencoded::byte_serialize(sources.as_bytes()).collect::<String>();
            let lookup = format!("/api/torrents?{query}&source={selected}&order=DESC&sortBy=size_bytes&limit=1000&enrich=0&allCached=1");
            let rows = request(&lookup, "").unwrap();
            let mut counts = std::collections::BTreeMap::new();
            let mut invalid = 0;
            for row in rows["items"].as_array().unwrap() {
                // Identical releases are merged into a comma-separated list of sources.
                let names = row["source"]
                    .as_str()
                    .unwrap_or("")
                    .split(',')
                    .map(str::trim);
                if row["title"].as_str().is_none_or(|s| s.trim().is_empty())
                    || row["id"].is_null()
                    || !names
                        .clone()
                        .any(|name| sources.split(',').any(|s| s == name))
                {
                    invalid += 1;
                }
                for name in names {
                    *counts.entry(name).or_insert(0usize) += 1;
                }
            }
            println!(
                "LAB {}",
                json!({"ok":ok,"index":id,"completed":state["completed"],"states":state["sources"],"rows":counts,"invalid":invalid})
            );
        });
    }
}
