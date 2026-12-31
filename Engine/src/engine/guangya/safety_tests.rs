use super::super::{guangya, random_hex, transport, QrAttempt, Token, API_ORIGIN};
use super::*;

#[test]
fn listing_does_not_bind_receipts_to_embedded_or_conflicting_hashes() {
    let h = "0123456789abcdef0123456789abcdef01234567";
    let task = |url: String| task_hash(None, &json!({"res":url,"taskId":"51"}));
    assert_eq!(task(format!("magnet:?xt=urn%3Abtih%3A{h}")), h);
    assert_eq!(task(format!("magnet:?dn=urn:btih:{h}")), "gytask-51");
    assert_eq!(
        task(format!(
            "magnet:?xt=urn:btih:{h}&xt=urn:btih:{}",
            "a".repeat(40)
        )),
        "gytask-51"
    );
}

fn page(first: usize, n: usize, total: usize) -> Value {
    let rows: Vec<_> = (first..first + n)
        .map(|i| json!({"fileId":i+1,"fileName":"Item","parentId":"root","resType":1}))
        .collect();
    json!({"list":rows,"total":total})
}

#[test]
fn only_complete_snapshots_can_authorize_changes() {
    for (n, total) in [(50, 120), (0, 150), (5000, 5100), (100, 101)] {
        let mut l = Listing::default();
        for i in (0..n.max(1)).step_by(100) {
            l.page(&page(i, (n - i).min(100), total), "root").unwrap();
        }
        assert_eq!(l.rows.len(), n);
        assert!(l.require_complete().is_err());
    }
    let mut l = Listing::default();
    assert!(l.page(&page(0, 100, 120), "root").unwrap());
    assert!(!l.page(&page(100, 20, 120), "root").unwrap());
    assert_eq!(l.require_complete().unwrap().len(), 120);
    for bad in [
        page(0, 50, 120),
        page(100, 50, 150),
        json!({"total":"120.2","list":[]}),
        json!({"total":0,"list":"bad"}),
    ] {
        let mut l = Listing::default();
        l.page(&page(0, 100, 120), "root").unwrap();
        assert!(l.page(&bad, "root").is_err());
    }
    assert!(Listing::default().page(&page(0, 1, 1), "another").is_err());
    let mut l = Listing::default();
    l.page(&json!({"list":[]}), "root").unwrap();
    assert!(!l.complete);
    assert!(Listing::default().page(&json!({"total":0}), "root").is_ok());
}

#[test]
fn deletion_needs_parent_consent_and_terminal_confirmation() {
    for body in [
        json!({"id":"1","confirmed":true}),
        json!({"id":"1","parentCid":"1","confirmed":true}),
        json!({"id":"1","parentCid":"2"}),
        json!({"id":"0","parentCid":"2","confirmed":true}),
    ] {
        assert!(delete_target(&body).is_err());
    }
    assert!(delete_target(&json!({"id":"1","parentCid":"2","confirmed":true})).is_ok());
    for state in [Value::Null, json!(0), json!(1), json!("2")] {
        assert!(deletion_result(&json!({"data":{"status":state}}))
            .unwrap()
            .is_none());
    }
    assert!(deletion_result(&json!({"data":{"status":3}})).is_err());
    assert!(deletion_result(&json!({"data":{"status":2}}))
        .unwrap()
        .is_some());
}

#[test]
fn replaced_qr_or_stale_refresh_cannot_take_over() {
    let path = std::env::temp_dir().join(format!("gy-{}.json", random_hex(16)));
    let service = Guangya::new(Default::default(), path.clone());
    let sign_in = |id: &str| {
        let request = service.bind();
        let attempt = QrAttempt {
            device_code: "dummy".into(),
            expires_at: now_ms() + 30000,
            interval_ms: 1000,
            last_poll: 0,
        };
        *request.qr.lock() = Some(("active".into(), Some(attempt)));
        let token = Token {
            sub: id.into(),
            access_token: random_hex(6),
            ..Default::default()
        };
        assert!(request.accept_qr("obsolete", token.clone()).is_err());
        request.accept_qr("active", token).unwrap()
    };
    let session = sign_in("A");
    let first = service.bind();
    first.operations.lock().insert("id".into(), json!({}));
    let token = first.token().unwrap();
    first.refreshed(token.clone()).unwrap();
    assert_eq!(first.session(), Some(session.clone()));
    assert_ne!(sign_in("A"), session);
    sign_in("B");
    assert!(first.check().is_err());
    assert!(first.refreshed(token.clone()).is_err());
    assert!(first.sign_out().is_err());
    let second = service.bind();
    assert!(second.operations.lock().is_empty());
    assert!(second.refreshed(token).is_err());
    assert_eq!(second.token().unwrap().sub, "B");
    second.sign_out().unwrap();
    assert!(!path.exists());
}

#[test]
fn retry_reads_only() {
    for path in [
        "/assets/v1/get_assets",
        "/userres/v1/file/get_file_list",
        "/cloudcollection/v1/list_task",
    ] {
        assert!(transport::safe_read(&format!("{API_ORIGIN}{path}")));
    }
    for path in [
        "/userres/v1/file/delete_file",
        "/cloudcollection/v1/create_task",
        "/v1/auth/token",
    ] {
        assert!(!transport::safe_read(&format!("{API_ORIGIN}{path}")));
    }
}

#[tokio::test]
async fn changing_or_clearing_a_client_retires_sign_in_and_even_a_late_refresh() {
    use crate::engine::{credentials, fixture};
    let engine = fixture::engine().await;
    let service = guangya(&engine);
    let mut updates = credentials::subscribe(&engine);
    for (old, new) in [("client-a", "client-b"), ("client-b", "")] {
        credentials::save(&engine, "guangya", &json!({"clientID":old}))
            .await
            .unwrap();
        let attempt = service.bind();
        *attempt.qr.lock() = Some((
            "first".into(),
            Some(QrAttempt {
                device_code: "private".into(),
                expires_at: now_ms() + 30000,
                interval_ms: 1000,
                last_poll: 0,
            }),
        ));
        let token = Token {
            sub: "fixture".into(),
            access_token: random_hex(6),
            client_generation: attempt.state.client.1.clone(),
            ..Default::default()
        };
        attempt.accept_qr("first", token.clone()).unwrap();
        let before = service.bind();
        *before.qr.lock() = Some((
            "later".into(),
            Some(QrAttempt {
                device_code: "private".into(),
                expires_at: now_ms() + 30000,
                interval_ms: 1000,
                last_poll: 0,
            }),
        ));
        let saved = std::fs::read(&service.file).unwrap();
        while updates.try_recv().is_ok() {}
        let values = if new.is_empty() {
            json!({})
        } else {
            json!({"clientID":new})
        };
        credentials::save(&engine, "guangya", &values)
            .await
            .unwrap();
        assert_eq!(updates.try_recv().unwrap(), "guangya");
        assert!(before.refreshed(token.clone()).is_err());
        assert!(before.accept_qr("later", token).is_err());
        assert!(service.bind().session().is_none());
        assert_eq!(service.bind().client_id(), new);
        assert!(!service.file.exists());
        // Simulate a crash after persisting credentials, before removing the old token.
        std::fs::write(&service.file, saved).unwrap();
        let restarted = Guangya::new(Arc::downgrade(&engine), service.file.clone());
        assert!(restarted.bind().token().is_none());
    }
    drop(service);
    fixture::close(engine).await;
}
