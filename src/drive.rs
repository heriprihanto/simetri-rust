use crate::{AppState, db, web::Upload};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Account {
    client_email: String,
    private_key: String,
    private_key_id: Option<String>,
}
#[derive(Serialize)]
struct Assertion<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: i64,
    exp: i64,
}
async fn access_token(s: &AppState) -> Result<String> {
    let mut cache = s.drive_token.lock().await;
    let now = chrono::Utc::now().timestamp();
    if let Some((token, expiry)) = cache.as_ref().filter(|(_, e)| *e > now + 60) {
        let _ = expiry;
        return Ok(token.clone());
    }
    let bytes = tokio::fs::read(&s.config.service_account)
        .await
        .context("Kredensial Google Drive belum tersedia")?;
    let account: Account =
        serde_json::from_slice(&bytes).context("Kredensial Google Drive tidak valid")?;
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = account.private_key_id;
    let assertion = jsonwebtoken::encode(
        &header,
        &Assertion {
            iss: &account.client_email,
            scope: "https://www.googleapis.com/auth/drive",
            aud: "https://oauth2.googleapis.com/token",
            iat: now,
            exp: now + 3600,
        },
        &jsonwebtoken::EncodingKey::from_rsa_pem(account.private_key.as_bytes())?,
    )?;
    let response: Value = s
        .http
        .post(&s.services.oauth_token)
        .form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
            ("assertion", &assertion),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let token = db::text(&response, "access_token").to_owned();
    if token.is_empty() {
        bail!("Token Drive kosong")
    }
    *cache = Some((
        token.clone(),
        now + response["expires_in"].as_i64().unwrap_or(3600),
    ));
    Ok(token)
}
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}
pub async fn folder(s: &AppState, name: &str, parent: &str) -> Result<String> {
    let token = access_token(s).await?;
    let mut q = format!(
        "mimeType='application/vnd.google-apps.folder' and trashed=false and name='{}'",
        escape(name)
    );
    q.push_str(&format!(
        " and '{}' in parents",
        escape(if parent.is_empty() { "root" } else { parent })
    ));
    let found: Value = s
        .http
        .get(&s.services.drive_files)
        .bearer_auth(&token)
        .query(&[
            ("q", q.as_str()),
            ("fields", "files(id)"),
            ("supportsAllDrives", "true"),
            ("includeItemsFromAllDrives", "true"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    if let Some(id) = found["files"]
        .as_array()
        .and_then(|v| v.first())
        .and_then(|v| v["id"].as_str())
    {
        return Ok(id.to_owned());
    }
    let mut metadata = json!({"name":name,"mimeType":"application/vnd.google-apps.folder"});
    if !parent.is_empty() {
        metadata["parents"] = json!([parent]);
    }
    let created: Value = s
        .http
        .post(&s.services.drive_files)
        .bearer_auth(&token)
        .query(&[("supportsAllDrives", "true"), ("fields", "id")])
        .json(&metadata)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    created["id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("Folder Drive tidak terbentuk"))
}
pub async fn folder_for(s: &AppState, kind: &str, record: &Value) -> Result<String> {
    let year = if kind == "kejadian" {
        db::text(record, "tanggal_kejadian")
    } else if kind == "agenda" {
        db::text(record, "tanggal")
    } else {
        db::text(record, "tanggal_surat")
    }
    .get(..4)
    .unwrap_or("2026");
    let root = match kind {
        "kejadian" => "SIMETRI_KRONOLOGI",
        "agenda" => &s.config.gallery_folder,
        _ => &s.config.archive_folder,
    };
    let root = folder(s, root, &s.config.drive_parent).await?;
    let mut result = folder(s, year, &root).await?;
    if kind == "kejadian" {
        let doc = db::get(
            &s.pool,
            "dokumen_perencanaans",
            record["dokumen_id"].as_i64().unwrap_or(0),
        )
        .await?;
        let name = db::text(&doc, "nama").chars().take(40).collect::<String>();
        result = folder(s, &name, &result).await?;
    }
    if kind == "agenda" {
        result = folder(
            s,
            &format!(
                "{}_{}",
                db::text(record, "tanggal"),
                db::text(record, "judul")
                    .chars()
                    .take(50)
                    .collect::<String>()
            ),
            &result,
        )
        .await?;
    }
    Ok(result)
}
pub async fn upload(s: &AppState, file: &Upload, parent: &str) -> Result<Value> {
    let token = access_token(s).await?;
    let boundary = format!("simetri_{:032x}", rand::random::<u128>());
    let mut meta = json!({"name":file.filename});
    if !parent.is_empty() {
        meta["parents"] = json!([parent]);
    }
    let mime = if file.mime.contains(['\r', '\n']) {
        "application/octet-stream"
    } else {
        &file.mime
    };
    let mut body=format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
    body.extend_from_slice(&file.bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut remote: Value = s
        .http
        .post(&s.services.drive_upload)
        .bearer_auth(&token)
        .query(&[
            ("uploadType", "multipart"),
            ("supportsAllDrives", "true"),
            ("fields", "id,webViewLink,webContentLink"),
        ])
        .header(
            "Content-Type",
            format!("multipart/related; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = db::text(&remote, "id").to_owned();
    if id.is_empty() {
        bail!("Upload Drive tidak mengembalikan ID")
    }
    if remote["webViewLink"].is_null() {
        remote["webViewLink"] = json!(format!("https://drive.google.com/file/d/{id}/view"));
    }
    if remote["webContentLink"].is_null() {
        remote["webContentLink"] = json!(format!(
            "https://drive.google.com/uc?export=download&id={id}"
        ));
    }
    // Match the existing application's read-only public attachment links.
    let permission = s
        .http
        .post(format!("{}/{id}/permissions", s.services.drive_files))
        .bearer_auth(&token)
        .query(&[("supportsAllDrives", "true")])
        .json(&json!({"role":"reader","type":"anyone"}))
        .send()
        .await;
    if !permission.as_ref().is_ok_and(|r| r.status().is_success()) {
        tracing::warn!(file_id=%id,"Drive tetap mengikuti izin folder; izin tautan publik tidak diterapkan");
    }
    Ok(remote)
}
pub async fn delete(s: &AppState, id: &str) -> Result<()> {
    if id.is_empty() {
        return Ok(());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("ID Drive tidak valid")
    }
    let token = access_token(s).await?;
    let response = s
        .http
        .delete(format!("{}/{id}", s.services.drive_files))
        .bearer_auth(token)
        .query(&[("supportsAllDrives", "true")])
        .send()
        .await?;
    if response.status() != reqwest::StatusCode::NOT_FOUND {
        response.error_for_status()?;
    }
    Ok(())
}
pub fn attachment(kind: &str, parent: i64, user: &Value, file: &Upload, remote: &Value) -> Value {
    let table = match kind {
        "kejadian" => "lampiran_kejadians",
        "agenda" => "foto",
        _ => "attachment_surat",
    };
    let mut r = db::defaults(table);
    r[match kind {
        "kejadian" => "kejadian_id",
        "agenda" => "agenda_id",
        _ => "surat_id",
    }] = json!(parent);
    r["mime_type"] = json!(file.mime);
    if kind == "kejadian" {
        r["judul"] = json!(file.filename);
        r["file_name"] = json!(file.filename);
        r["file_size"] = json!(file.bytes.len());
        r["g_drive_file_id"] = remote["id"].clone();
        r["g_drive_web_view_link"] = remote["webViewLink"].clone();
        r["g_drive_download_link"] = remote["webContentLink"].clone();
    } else {
        r["filename"] = json!(file.filename);
        r["size_bytes"] = json!(file.bytes.len());
        r["drive_file_id"] = remote["id"].clone();
        r["drive_link"] = remote["webViewLink"].clone();
        r["uploaded_by_id"] = user["id"].clone();
    }
    r
}
