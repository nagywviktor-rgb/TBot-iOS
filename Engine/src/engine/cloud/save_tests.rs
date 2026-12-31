use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn save_uses_only_one_unambiguous_download_identity() {
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let other = "8899aabbccddeeff00112233445566778899aabb";
    let xt = format!("xt=urn:btih:{hash}");
    for malformed in [
        format!("magnet:?{xt}&xt=urn:btih:{other}"),
        format!("magnet:?{xt}&xt=urn%3Abtih%3A{other}"),
        format!("magnet:?dn=filename?{xt}"),
        format!("magnet:?dn=test#?{xt}"),
        format!("magnet:?{xt}&xt=urn:btih:bad"),
    ] {
        assert!(
            api::normalize_magnet(Some(&json!(malformed)), None)
                .unwrap()
                .is_err(),
            "{malformed}"
        );
    }
    let v2 = format!("1220{}", "ab".repeat(32));
    let link = format!("magnet:?dn=My%20Title&xt=urn%3Abtih%3A{hash}&{xt}&xt=urn:btmh:{v2}&tr=https%3A%2F%2Fexample.org#end");
    let saved = api::normalize_magnet(Some(&json!(link)), None)
        .unwrap()
        .unwrap();
    assert_eq!(saved.hash, hash);
    assert_eq!(saved.magnet.matches("urn:btih:").count(), 1);
    assert!(saved.magnet.contains(&format!("xt=urn:btmh:{v2}")));
    assert!(saved.magnet.contains("dn=My%20Title"));
    assert!(saved.magnet.contains("tr=https%3A%2F%2Fexample.org"));
    assert!(!saved.magnet.contains('#'));
}

#[test]
fn completion_uses_terminal_state_only() {
    for progress in [
        json!(99.49),
        json!(99.5),
        json!(99.97),
        json!("99.5%"),
        json!(100),
    ] {
        assert!(!api::remote_done(
            &json!({"status":1, "done":false, "percentDone":progress})
        ));
        assert!(!api::remote_done(&json!({"percent":progress})));
    }
    assert_eq!(api::parse_percent(&json!({"percentDone":"99.97%"})), 99.97);
    assert_eq!(api::parse_percent(&json!({"percentDone":"100oops"})), 0.);
    assert!(api::remote_done(&json!({"status":"2"})));
    assert!(api::remote_done(&json!({"done":true})));
    for task in [
        json!({"status":-1,"done":true}),
        json!({"status":2,"done":false}),
        json!({"status":"2x"}),
        json!({"status":2,"failed":true}),
    ] {
        assert!(!api::remote_done(&task));
    }
}

#[tokio::test]
async fn repeat_save_cannot_delete_a_task_or_resubmit() {
    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let changes = Arc::new(AtomicUsize::new(0));
    let seen = changes.clone();
    let current = Arc::new(Mutex::new(Value::Null));
    let item = current.clone();
    let service = axum::Router::new().fallback(move |uri: Uri| {
        let answer = match (uri.path(), parse_query(&uri).get("ac").map(String::as_str)) {
            ("/115.com/", Some("space")) => {
                json!({"state":true,"sign":"fixture","time":1700000001})
            }
            ("/115.com/web/lixian/", Some("task_lists")) => json!({
                "state":true,"count":1,"page_count":1,"tasks":[item.lock().clone()]
            }),
            ("/webapi.115.com/files", _) => json!({"state":true,"count":0,"data":[]}),
            _ => {
                seen.fetch_add(1, Ordering::SeqCst);
                json!({"state":false,"error_msg":"Write refused"})
            }
        };
        async move { axum::Json(answer) }
    });
    let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let cookie_file = std::env::temp_dir().join(format!(
        "115-test-{}.json",
        super::super::session::random_uuid()
    ));
    std::fs::write(
        &cookie_file,
        json!({"UID":"test","CID":"fixture","SEID":"fixture"}).to_string(),
    )
    .unwrap();
    let cloud = Cloud::new(super::super::Setup {
        base: Some(format!("http://{address}")),
        pacing: false,
        cookies_file: cookie_file.clone(),
        now: Arc::new(|| 1_700_000_005_000),
        client_for: Arc::new(move |url| {
            assert_eq!(url.host_str(), Some("127.0.0.1"));
            assert_eq!(url.port(), Some(address.port()));
            let client = client.clone();
            Box::pin(async move { Ok(client) })
        }),
    });
    let auth = cloud.read_latest(&Ctx::default()).await.unwrap();
    let uri = "/api/115/offline-add".parse().unwrap();
    let id = super::super::session::random_uuid();
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    for bad in [
        json!({"operationId":id,"magnet":magnet}),
        json!({"cloudSession":"stale","operationId":id,"magnet":magnet}),
        json!({"cloudSession":auth.session,"magnet":magnet}),
    ] {
        let response = handle(
            cloud.clone(),
            Route::OfflineAdd,
            &uri,
            Bytes::from(bad.to_string()),
        )
        .await;
        assert!(matches!(response.status, 400 | 409));
        assert_eq!(changes.load(Ordering::SeqCst), 0);
    }
    let owner = cloud
        .key(
            &Ctx {
                owner: Some(auth.session.clone()),
            },
            auth.header(),
        )
        .unwrap();
    cloud
        .saves
        .submit(&owner, &id, HASH, |op, verify| {
            assert!(!verify);
            async move {
                op.lock().state = "submitting".into();
                Ok(json!({"success":false,"uncertain":true}))
            }
            .boxed()
        })
        .await
        .unwrap();
    for (task, id, success) in [
        (
            json!({"info_hash":"2123456789abcdef0123456789abcdef01234567","status":1}),
            id.clone(),
            false,
        ),
        (
            json!({"info_hash":HASH,"status":1,"wp_path_id":"123","name":"Test"}),
            super::super::session::random_uuid(),
            true,
        ),
        (
            json!({"info_hash":HASH,"status":1,"wp_path_id":"123","name":"Test"}),
            id.clone(),
            true,
        ),
    ] {
        *current.lock() = task;
        let request =
            json!({"operationId":id,"cloudSession":auth.session,"title":"Test","magnet":magnet});
        let response = handle(
            cloud.clone(),
            Route::OfflineAdd,
            &uri,
            Bytes::from(request.to_string()),
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.body);
        assert_eq!(response.body["success"], success);
        assert_eq!(response.body["operationId"], id);
        assert_eq!(changes.load(Ordering::SeqCst), 0);
    }
    for (pct, state) in [(99.49, 1), (99.5, 1), (99.97, 1), (100., 2), (50., -1)] {
        *current.lock() = json!({"info_hash":HASH,"status":state,"done":state==2,"percentDone":pct,
                "add_time":1700000000,"wp_path_id":"123","file_id":"987","name":"Test"});
        let body = json!({"cloudSession":auth.session,"title":"Test","magnet":format!("magnet:?xt=urn:btih:{HASH}"),"operationId":super::super::session::random_uuid()});
        let result = handle(
            cloud.clone(),
            Route::OfflineAdd,
            &"/api/115/offline-add".parse().unwrap(),
            Bytes::from(body.to_string()),
        )
        .await;
        assert_eq!(changes.load(Ordering::SeqCst), 0);
        if state == 1 {
            assert_eq!(result.status, 200);
            assert_eq!(result.body["duplicate"], true);
            assert_eq!(result.body["operationId"], body["operationId"]);
        } else {
            assert_eq!(result.status, 409);
        }
    }
    for prior in [2, -1] {
        cloud.state.lock().insert_task(Tracked {
            owner: auth.session.clone(),
            hash: HASH.into(),
            ..Default::default()
        });
        cloud.update_tracked(&json!({"status":prior,"info_hash":HASH,"percentDone":100}));
        cloud.state.lock().expire_terminal(cloud.now());
        let resumed = cloud
            .update_tracked(&json!({"status":1,"info_hash":HASH,"percentDone":98.25}))
            .unwrap();
        assert_eq!(resumed.status, "downloading");
        assert!(!resumed.done && !resumed.failed && resumed.finished_at == 0);
        assert_eq!(resumed.percent, 98.25);
    }
    server.abort();
    std::fs::remove_file(cookie_file).unwrap();
}

#[tokio::test]
async fn both_providers_keep_session_guards_and_only_register_phone_operations() {
    use crate::engine::fixture;
    let engine = fixture::engine().await;
    for provider in ["115", "guangya"] {
        for action in ["offline-add", "delete"] {
            let route = format!("/api/{provider}/{action}");
            assert_eq!(fixture::call(&engine, &route, None).await.0, 404);
            let (status, reply) =
                fixture::call(&engine, &route, Some(json!({"cloudSession": "retired"}))).await;
            assert_eq!(status, 409, "{route} {reply}");
        }
        for action in ["offline-remove", "offline-cancel", "save-file", "sign-out"] {
            let route = format!("/api/{provider}/{action}");
            assert_eq!(fixture::call(&engine, &route, Some(json!({}))).await.0, 404);
        }
    }
    for route in [
        "/api/guangya/offline-tasks",
        "/api/115/offline-lookup",
        "/api/115/folder-bitrate",
        "/api/115/file-bitrate",
    ] {
        assert_eq!(fixture::call(&engine, route, None).await.0, 404);
    }
    fixture::close(engine).await;
}
