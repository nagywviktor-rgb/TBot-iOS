use std::ffi::{CStr, CString};
use tbot_mobile::mobile::{tbot_call, tbot_free, tbot_start};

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
fn private_fields_are_not_returned_to_swift() {
    let root = std::env::temp_dir().join(format!("bridge-test-{}", rand::random::<u64>()));
    let path = CString::new(root.to_str().unwrap()).unwrap();
    assert!(unsafe { tbot_start(path.as_ptr()) });
    let sentinel = format!("test-{}", rand::random::<u64>());
    let route = "/api/source-credentials";
    let save = serde_json::json!({"source":"guangya","values":{"clientID":sentinel}});
    let result = invoke(route, &save.to_string());
    assert_eq!(result["value"]["source"]["configured"], true);
    assert!(!result.to_string().contains(&sentinel));
    let list = invoke(route, "");
    assert!(!list.to_string().contains(&sentinel));
    let keep = invoke(route, r#"{"source":"guangya","values":{"clientID":null}}"#);
    assert_eq!(keep["value"]["source"]["configured"], true);
    assert!(!keep.to_string().contains(&sentinel));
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
    assert!(!unchanged.to_string().contains(&sentinel));
    for (field, replacement) in [
        ("username", "other"),
        ("host", "https://other.invalid"),
        ("host", "http://example.invalid"),
    ] {
        let mut changed = entry.clone();
        changed["values"][field] = replacement.into();
        assert!(invoke(route, &changed.to_string())["error"].is_string());
    }
    assert!(!invoke(route, "").to_string().contains(&sentinel));
    entry["values"]["host"] = "http://example.invalid:5244".into();
    entry["values"]["password"] = sentinel.clone().into();
    let http = invoke(route, &entry.to_string());
    assert_eq!(http["value"]["source"]["configured"], true);
    assert!(!http.to_string().contains(&sentinel));
    assert!(invoke(route, "").to_string().contains("http://example.invalid:5244"));
    let clear = invoke(route, r#"{"source":"guangya","values":{}}"#);
    assert_eq!(clear["value"]["source"]["configured"], false);
    assert!(invoke("/api/guangya/qr/token", "")["error"].is_string());
    assert!(invoke("/api/115/delete", "{}")["error"].is_string());
}
