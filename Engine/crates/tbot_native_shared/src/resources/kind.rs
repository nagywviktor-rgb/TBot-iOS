use super::super::{arg, string_or_empty, truthy};
use super::activity;
use serde_json::{json, Value};
const PROVIDERS: &[(&str, &str, &[&str])] = &[
    ("115", "115 Cloud", &["115.com", "115cdn.com", "anxia.com"]),
    ("aliyun", "Aliyun Drive", &["alipan.com", "aliyundrive.com"]),
    ("baidu", "Baidu Netdisk", &["pan.baidu.com"]),
    ("quark", "Quark Drive", &["pan.quark.cn"]),
    ("uc", "UC Drive", &["drive.uc.cn"]),
    (
        "123",
        "123 Cloud",
        &[
            "123pan.com",
            "123pan.cn",
            "123684.com",
            "123865.com",
            "123912.com",
        ],
    ),
    ("xunlei", "Xunlei Cloud", &["pan.xunlei.com"]),
    ("pikpak", "PikPak", &["mypikpak.com"]),
    ("tianyi", "Tianyi Cloud", &["cloud.189.cn"]),
    ("onedrive", "OneDrive", &["1drv.ms", "onedrive.live.com"]),
    ("gdrive", "Google Drive", &["drive.google.com"]),
    ("mega", "MEGA", &["mega.nz", "mega.io"]),
];
fn safe(v: &Value) -> Option<url::Url> {
    let s = string_or_empty(v);
    let u = url::Url::parse(s.trim_matches(super::super::js_whitespace)).ok()?;
    if matches!(u.scheme(), "http" | "https")
        && u.username().is_empty()
        && u.password().unwrap_or("").is_empty()
    {
        Some(u)
    } else {
        None
    }
}
pub fn describe(v: &Value) -> Value {
    let row = if v.is_string() {
        json!({"magnet_link":v})
    } else {
        v.clone()
    };
    let link = string_or_empty(if truthy(&row["magnet_link"]) {
        &row["magnet_link"]
    } else {
        &row["magnetLink"]
    });
    let link = link.trim_matches(super::super::js_whitespace);
    let lower = link.to_ascii_lowercase();
    let meta = activity::metadata(&row["resource_meta"]);
    if lower.starts_with("magnet:") {
        return json!({"kind":"magnet","label":"Magnet","external":false});
    }
    if lower.starts_with("ed2k:") {
        return json!({"kind":"ed2k","label":"eD2k","external":false});
    }
    if let Some(u) = safe(&json!(link)) {
        let host = u.host_str().unwrap_or("");
        let provider = PROVIDERS.iter().find(|p| {
            p.2.iter()
                .any(|h| host == *h || host.ends_with(&format!(".{h}")))
        });

        if let Some(provider) = provider {
            let (id, label) = (provider.0.to_owned(), provider.1.to_owned());
            let code = meta
                .get("code")
                .filter(|v| truthy(v))
                .map(string_or_empty)
                .unwrap_or_else(|| {
                    u.query_pairs()
                        .find(|(k, _)| k == "password")
                        .filter(|(_, v)| !v.is_empty())
                        .or_else(|| u.query_pairs().find(|(k, _)| k == "pwd"))
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_default()
                });
            return json!({"kind":"cloud","provider":id,"label":label,"external":id!="115","url":u.as_str(),"code":code,"unavailable":meta.get("unavailable")==Some(&Value::Bool(true))});
        }
    }
    let torrent = super::super::cached_regex(r"(?i)\.torrent(?:[?#]|$)").is_match(link)
        || lower.starts_with("pending:alist:")
        || link.starts_with('/')
        || truthy(&row["alist_path"]);
    json!({"kind":if torrent||lower.starts_with("pending:")||link.is_empty(){"torrent"}else{"download"},"label":if torrent{"Torrent"}else if lower.starts_with("pending:")||link.is_empty(){"Torrent / Magnet"}else{"Download link"},"external":false})
}
pub fn dispatch(path: &str, a: &[Value]) -> Option<Result<Value, String>> {
    let k = path.strip_prefix("resource-type.")?;
    Some(Ok(match k {
        "metadata" => Value::Object(activity::metadata(&arg(a, 0)["resource_meta"])),
        "safeUrl" => safe(arg(a, 0))
            .map(|u| json!(u.as_str()))
            .unwrap_or(Value::Null),
        "describe" => describe(arg(a, 0)),
        "is115Share" => {
            let d = describe(arg(a, 0));
            json!(d["kind"] == "cloud" && d["provider"] == "115")
        }
        "matchingTitle" => json!(matching_title(&string_or_empty(arg(a, 0)))),
        _ => return None,
    }))
}
pub fn matching_title(s: &str) -> String {
    let r = super::super::cached_regex(
        r"流媒体正式版|偷跑超清泄露版|(?:HD)?高清泄露版|流媒体泄露版|泄露版|纯净版|无水印|(?:百度|夸克|阿里|迅雷)网盘|简中字幕|内嵌简英|内嵌中英双字",
    );
    let s = r.replace_all(s, " ");
    super::super::cached_regex(r"[0-9]{1,2}月[0-9]{1,2}日更新")
        .replace_all(&s, " ")
        .to_string()
}
