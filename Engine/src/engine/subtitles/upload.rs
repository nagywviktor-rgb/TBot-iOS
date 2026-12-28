use super::{cloud, Failure, Http};
use cloud::{
    http::{form, Req, BROWSER_UA},
    safety, Cloud, Ctx,
};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

fn has_fid(row: &Value) -> bool {
    !matches!(row.get("fid"), None | Some(Value::Null))
        && row.get("fid") != Some(&Value::String(String::new()))
}

pub fn verified(rows: &[Value], target: &str, size: usize, sha1: &str) -> bool {
    let matching: Vec<_> = rows
        .iter()
        .filter(|r| r["n"].as_str() == Some(target) && has_fid(r))
        .collect();
    if matching.len() != 1 || sha1.is_empty() {
        return false;
    }
    let row = matching[0];
    let bytes = row["s"]
        .as_u64()
        .or_else(|| row["s"].as_str().and_then(|s| s.parse().ok()));
    let sha = row["sha"]
        .as_str()
        .or_else(|| row["sha1"].as_str())
        .unwrap_or("");
    bytes == Some(size as u64) && sha.eq_ignore_ascii_case(sha1)
}

fn upload_url(value: &Value) -> Result<String, Failure> {
    let host = value["host"]
        .as_str()
        .ok_or_else(|| Failure::new("retry", "115 did not supply an upload host.", 300))?;

    let host = host
        .strip_prefix("http://")
        .map(|s| format!("https://{s}"))
        .unwrap_or_else(|| host.to_string());
    let url = url::Url::parse(&host)
        .map_err(|_| Failure::new("retry", "115 supplied an invalid upload host.", 300))?;
    if url.scheme() != "https"
        || !url
            .host_str()
            .is_some_and(|h| h.ends_with(".aliyuncs.com") || h.ends_with(".115.com"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(Failure::new(
            "needs_review",
            "115 supplied an unrecognized upload host.",
            0,
        ));
    }
    Ok(host)
}

fn multipart(init: &Value, name: &str, bytes: &[u8]) -> Result<(String, Vec<u8>), Failure> {
    let boundary = format!("TBot{}", cloud::session::random_uuid().replace('-', ""));
    let mut body = Vec::new();
    let mut field = |name: &str, value: &str| {
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    };
    field("name", name);
    for (key, remote) in [
        ("key", "object"),
        ("policy", "policy"),
        ("OSSAccessKeyId", "accessid"),
        ("callback", "callback"),
        ("signature", "signature"),
    ] {
        let value = init[remote]
            .as_str()
            .filter(|s| !s.is_empty() && !s.contains(['\r', '\n']))
            .ok_or_else(|| {
                Failure::new(
                    "retry",
                    "115 returned incomplete upload authorization.",
                    300,
                )
            })?;
        field(key, value);
    }
    field("success_action_status", "200");
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/x-subrip\r\n\r\n").as_bytes());
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Ok((format!("multipart/form-data; boundary={boundary}"), body))
}

pub(super) struct Prepared {
    client: reqwest::Client,
    url: url::Url,
    content_type: String,
    body: Vec<u8>,
}

pub(super) async fn prepare(
    cloud: &Arc<Cloud>,
    ctx: &Ctx,
    auth: &cloud::session::Auth,
    http: &Http,
    force: bool,
    parent: &str,
    video_id: &str,
    video_name: &str,
    name: &str,
    bytes: &[u8],
) -> Result<Prepared, Failure> {
    safety::id_str(parent, true)?;
    if bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
        return Err(Failure::new(
            "needs_review",
            "Subtitle file exceeds the upload limit.",
            0,
        ));
    }
    let init = cloud
        .send(
            ctx,
            Req::post(
                "https://uplb.115.com/3.0/sampleinitupload.php",
                form(&[
                    ("filename", name.into()),
                    ("target", format!("U_1_{parent}")),
                    ("path", String::new()),
                    ("filesize", bytes.len().to_string()),
                ]),
                20000,
            )
            .headers(vec![
                ("User-Agent".into(), BROWSER_UA.into()),
                ("Cookie".into(), auth.header().into()),
                ("Referer".into(), "https://115.com/".into()),
            ]),
        )
        .await?
        .data;
    let logical = upload_url(&init)?;
    let (content_type, body) = multipart(&init, name, bytes)?;
    let url = http.url(&logical)?;
    let client = http.client(url.clone()).await?;
    let latest = cloud
        .list_folder_items(ctx, auth.header(), parent, None, Some(50))
        .await?;
    let items = latest
        .items
        .iter()
        .map(|row| safety::normalize_item(row, parent))
        .collect::<Result<Vec<_>, _>>()?;
    if !items
        .iter()
        .any(|item| item.id == video_id && item.name == video_name && !item.is_folder)
    {
        return Err(Failure::new(
            "needs_review",
            "Video was removed or renamed before upload. No subtitle was sent.",
            0,
        ));
    }

    if items.iter().any(|item| {
        !item.is_folder
            && if force {
                item.name == name
            } else {
                super::matching::existing_english(video_name, &item.name)
            }
    }) {
        return Err(Failure::new(
            "existing",
            "An English subtitle appeared before upload; it was preserved.",
            0,
        ));
    }
    cloud.key(ctx, auth.header())?;
    Ok(Prepared {
        client,
        url,
        content_type,
        body,
    })
}

pub(super) async fn dispatch(
    cloud: &Arc<Cloud>,
    ctx: &Ctx,
    auth: &cloud::session::Auth,
    prepared: Prepared,
) -> Result<(), Failure> {
    cloud.key(ctx, auth.header())?;
    let response = prepared
        .client
        .post(prepared.url)
        .header("Content-Type", prepared.content_type)
        .timeout(Duration::from_secs(30))
        .body(prepared.body)
        .send()
        .await;

    cloud.key(ctx, auth.header()).map_err(|_| {
        Failure::new(
            "upload_unknown",
            "Account changed during upload. Verification waits for the original account.",
            60,
        )
    })?;
    match response {
        Ok(response) => {
            let status = response.status();
            let body = super::read_capped(response, 1024 * 1024).await.map_err(|_| Failure::new(
                "upload_unknown", "Subtitle upload response was interrupted. Checking 115 without uploading another copy.", 60))?;
            upload_result(status, &body)
        }
        Err(_) => Err(Failure::new(
            "upload_unknown",
            "Upload response was lost. Checking 115 before any further upload.",
            60,
        )),
    }
}

fn upload_result(status: http::StatusCode, body: &[u8]) -> Result<(), Failure> {
    if !status.is_success() {
        return Err(Failure::new("upload_unknown", &format!(
            "115 subtitle upload returned HTTP {}. Checking the destination without uploading another copy.", status.as_u16()), 60));
    }
    let callback: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if callback["state"].as_bool() != Some(true) {
        return Err(Failure::new("upload_unknown",
            "115 did not confirm the subtitle upload. Checking the destination without uploading another copy.", 60));
    }
    Ok(())
}
