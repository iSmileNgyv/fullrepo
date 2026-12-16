//! First artifact transfer provider. The credential stays on the server, never on the device.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{io::Read, time::Duration};
const MAX_BYTES: usize = 20 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

fn invalid(message: &str) -> ApiError {
    ApiError::validation("artifact", message)
}
fn endpoint(raw: &str) -> Result<url::Url> {
    let u = url::Url::parse(raw).map_err(|_| invalid("Invalid Notion upload URL"))?;
    let id = u
        .path()
        .strip_prefix("/v1/mcp/file_uploads/")
        .and_then(|s| s.strip_suffix("/send"));
    if u.scheme() != "https"
        || u.host_str() != Some("api.notion.com")
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !id.is_some_and(|s| uuid::Uuid::parse_str(s).is_ok() && s.len() == 36)
    {
        return Err(invalid(
            "Only the prepared Notion HTTPS file upload endpoint is allowed",
        ));
    }
    Ok(u)
}
pub(super) async fn upload_notion(
    state: &AppState,
    workspace: &super::super::Workspace,
    fields: &Map<String, Value>,
) -> Result<Value> {
    let url = endpoint(
        fields
            .get("uploadUrl")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )?;
    let authorization = fields
        .get("authorization")
        .and_then(Value::as_str)
        .unwrap_or("");
    if authorization.len() > 4096
        || !authorization.starts_with("Bearer ")
        || authorization.len() <= 7
        || !authorization.bytes().all(|b| (32..127).contains(&b))
    {
        return Err(invalid(
            "A valid short-lived Bearer authorization header is required",
        ));
    }
    let id = fields
        .get("artifactId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let digest = id
        .strip_prefix("shot-")
        .and_then(|s| s.rsplit_once('-'))
        .and_then(|(u, h)| {
            (u.len() == 36
                && uuid::Uuid::parse_str(u).is_ok()
                && h.len() == 64
                && h.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
            .then_some(h)
        })
        .ok_or_else(|| invalid("Invalid screenshot artifact ID"))?;
    let mut bytes = Vec::new();
    let mut total = None;
    loop {
        let answer = state
            .runners
            .call(
                &workspace.runner_id,
                &workspace.id,
                tool::BROWSER,
                json!({"op":"artifact_read","worktree_id":workspace.id,"artifactId":id,
                "offset":bytes.len(),"length":CHUNK}),
                JOB_SECONDS,
            )
            .await
            .map_err(refusal)?;
        let size = answer["bytes"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= MAX_BYTES as u64)
            .ok_or_else(|| invalid("Artifact exceeds the Notion upload limit or is empty"))?
            as usize;
        if total.get_or_insert(size) != &size
            || answer["artifactId"] != id
            || answer["sha256"] != digest
            || answer["offset"].as_u64() != Some(bytes.len() as u64)
        {
            return Err(invalid("Artifact metadata changed during transfer"));
        }
        let data = STANDARD
            .decode(
                answer["data"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing artifact bytes"))?,
            )
            .map_err(|_| invalid("Invalid artifact encoding"))?;
        if data.is_empty() || data.len() > CHUNK || bytes.len() + data.len() > size {
            return Err(invalid("Invalid artifact chunk size"));
        }
        bytes.extend(data);
        if answer["nextOffset"].as_u64() != Some(bytes.len() as u64)
            || answer["eof"].as_bool() != Some(bytes.len() == size)
        {
            return Err(invalid("Invalid artifact range"));
        }
        if bytes.len() == size {
            break;
        }
    }
    if fullrepo_runner::protocol::sha256_hex(&bytes) != digest
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return Err(invalid("Screenshot checksum or PNG signature mismatch"));
    }
    let authorization = authorization.to_owned();
    let size = bytes.len();
    let receipt = tokio::task::spawn_blocking(move || send(url, &authorization, bytes))
        .await
        .map_err(|_| ApiError::new(502, "upload_failed", "Notion upload worker failed"))??;
    Ok(json!({"artifactId":id,"provider":"notion","bytes":size,"sha256":digest,"receipt":receipt}))
}
fn send(url: url::Url, authorization: &str, bytes: Vec<u8>) -> Result<Value> {
    let boundary = format!("fullrepo-{}", uuid::Uuid::new_v4());
    let mut body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"screenshot.png\"\r\nContent-Type: image/png\r\n\r\n").into_bytes();
    body.extend(bytes);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(90))
        .build();
    let response = agent.post(url.as_str()).set("Authorization",authorization)
        .set("Content-Type",&format!("multipart/form-data; boundary={boundary}"))
        .send_bytes(&body).map_err(|e| {
            let status = match e { ureq::Error::Status(code,_) => code, _ => 502 };
            ApiError::new(502,"upload_failed",format!("Notion upload failed (HTTP {status}); do not retry without checking upload status"))
        })?;
    if !(200..300).contains(&response.status()) {
        return Err(ApiError::new(
            502,
            "upload_failed",
            "Unexpected Notion response",
        ));
    }
    let mut output = Vec::new();
    response
        .into_reader()
        .take(65537)
        .read_to_end(&mut output)
        .map_err(|_| ApiError::new(502, "upload_failed", "Could not read Notion receipt"))?;
    if output.len() > 65536 {
        return Err(ApiError::new(
            502,
            "upload_failed",
            "Notion receipt too large",
        ));
    }
    let v: Value = serde_json::from_slice(&output)
        .map_err(|_| ApiError::new(502, "upload_failed", "Invalid Notion receipt"))?;
    // Only return the validated attachment reference, never echo provider headers or secrets.
    let source = v["markdown_source"]
        .as_str()
        .or_else(|| v["data"]["markdown_source"].as_str());
    let upload_id = url.path().split('/').nth(4).unwrap_or("");
    let expected = format!("file-upload://{upload_id}");
    if source != Some(expected.as_str()) {
        return Err(ApiError::new(502,"upload_receipt_unverified","Upload returned success but attachment reference could not be verified; check Notion before retrying"));
    }
    Ok(json!({"markdown_source":expected}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_notion_upload_endpoint() {
        let path = "/v1/mcp/file_uploads/12345678-1234-1234-1234-123456789abc/send";
        assert!(endpoint(&format!("https://api.notion.com{path}")).is_ok());
        for u in [
            format!("http://api.notion.com{path}"),
            format!("https://api.notion.com.evil.test{path}"),
            format!("https://api.notion.com{path}?token=x"),
            format!("https://api.notion.com:8443{path}"),
            "https://api.notion.com/v1/users".into(),
        ] {
            assert!(endpoint(&u).is_err());
        }
    }
}
