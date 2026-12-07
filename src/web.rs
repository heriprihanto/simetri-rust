use crate::{AppState, auth, db, sqlx, views};
use axum::{
    Json,
    body::Body,
    extract::{FromRequest, Multipart, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use chrono::{Datelike, NaiveDate};
use serde_json::{Value, json};
use std::collections::HashMap;

pub type ResponseResult = Result<Response, Error>;
#[derive(Debug)]
pub struct Error(pub StatusCode, pub String);
impl Error {
    pub fn bad(s: &str) -> Self {
        Self(StatusCode::BAD_REQUEST, s.into())
    }
    pub fn forbidden() -> Self {
        Self(StatusCode::FORBIDDEN, "Anda tidak memiliki akses".into())
    }
    pub fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "Tidak ditemukan".into())
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        if let Some(sqlx::Error::Database(d)) = e.downcast_ref::<sqlx::Error>() {
            if d.is_unique_violation() {
                return Self::bad("Data sudah terdaftar");
            }
            if d.is_foreign_key_violation() {
                return Self::bad("Data referensi tidak valid atau masih digunakan");
            }
        }
        tracing::error!(error=%format!("{e:#}"),"Request gagal");
        if e.to_string() == "Tidak ditemukan" {
            Self::missing()
        } else {
            Self(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Permintaan gagal diproses".into(),
            )
        }
    }
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match &e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                Self::bad("Data sudah terdaftar")
            }
            sqlx::Error::Database(d) if d.is_foreign_key_violation() => {
                Self::bad("Data referensi tidak valid atau masih digunakan")
            }
            _ => anyhow::Error::from(e).into(),
        }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"status":"error","reply":self.1}))).into_response()
    }
}
pub fn redirect(url: &str) -> Response {
    let mut r = StatusCode::SEE_OTHER.into_response();
    r.headers_mut()
        .insert(header::LOCATION, url.parse().expect("validated URL"));
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-cache, no-store, must-revalidate".parse().unwrap(),
    );
    r
}
pub fn trigger(name: &str) -> Response {
    let mut r = Html("").into_response();
    r.headers_mut().insert("HX-Trigger", name.parse().unwrap());
    r.headers_mut().insert("HX-Reswap", "none".parse().unwrap());
    r
}
fn hx(headers: &HeaderMap) -> bool {
    headers.get("HX-Request").is_some()
}
fn admin(user: &Value) -> Result<(), Error> {
    if user["role"] == "admin" {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
fn bidang(user: &Value) -> Result<(), Error> {
    if user["role"] == "admin" || user["role"] == "user_bidang" {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
pub async fn document_access(state: &AppState, user: &Value, id: i64) -> Result<Value, Error> {
    let doc = db::get(&state.pool, "dokumen_perencanaans", id).await?;
    if db::can_access_document(user, &doc) {
        Ok(doc)
    } else {
        Err(Error::forbidden())
    }
}
fn opd_access(user: &Value, id: &Value) -> Result<(), Error> {
    if user["role"] == "user_opd" && (user["opd_id"].is_null() || *id != user["opd_id"]) {
        Err(Error::forbidden())
    } else {
        Ok(())
    }
}
#[derive(Clone)]
pub struct Upload {
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}
#[derive(Default)]
pub struct FormData {
    pub fields: HashMap<String, Vec<String>>,
    pub files: Vec<Upload>,
}
impl FormData {
    pub fn text(&self, k: &str) -> &str {
        self.fields
            .get(k)
            .and_then(|s| s.first())
            .map(|s| s.trim())
            .unwrap_or("")
    }
    pub fn int(&self, k: &str) -> Option<i64> {
        self.text(k).parse().ok().filter(|i| *i > 0)
    }
    pub fn boolean(&self, k: &str) -> bool {
        matches!(self.text(k), "true" | "1" | "on")
    }
}
async fn parse_form(request: Request, state: &AppState) -> Result<FormData, Error> {
    let mut form = FormData::default();
    if request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .is_some_and(|s| s.starts_with("multipart/form-data"))
    {
        let mut multipart = Multipart::from_request(request, state)
            .await
            .map_err(|_| Error::bad("Form multipart tidak valid"))?;
        while let Some(field) = multipart
            .next_field()
            .await
            .map_err(|_| Error::bad("Upload tidak valid"))?
        {
            let key = field.name().unwrap_or("").to_owned();
            if let Some(filename) = field
                .file_name()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
            {
                let mime = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|_| Error::bad("Berkas terlalu besar atau tidak valid"))?
                    .to_vec();
                form.files.push(Upload {
                    filename,
                    mime,
                    bytes,
                });
            } else {
                let value = field
                    .text()
                    .await
                    .map_err(|_| Error::bad("Form tidak valid"))?;
                form.fields.entry(key).or_default().push(value);
            }
        }
    } else {
        let bytes = axum::body::to_bytes(request.into_body(), 50 * 1024 * 1024)
            .await
            .map_err(|_| Error::bad("Form terlalu besar"))?;
        let pairs: Vec<(String, String)> =
            serde_urlencoded::from_bytes(&bytes).map_err(|_| Error::bad("Form tidak valid"))?;
        for (k, v) in pairs {
            form.fields.entry(k).or_default().push(v);
        }
    }
    Ok(form)
}
fn args(query: &Value, user: &Value) -> Value {
    let mut v = query.clone();
    v["role"] = user["role"].clone();
    v["opd_id"] = user["opd_id"].clone();
    v["user_id"] = user["id"].clone();
    v
}
fn int_query(q: &Value, k: &str, default: i64) -> i64 {
    db::text(q, k).parse().unwrap_or(default)
}
fn as_map(rows: &[Value], key: &str, label: Option<&str>) -> Value {
    let mut map = serde_json::Map::new();
    for row in rows {
        let k = row[key]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| row[key].to_string());
        map.insert(
            k,
            label.map(|l| row[l].clone()).unwrap_or_else(|| row.clone()),
        );
    }
    Value::Object(map)
}
fn decorated(rows: Vec<Value>) -> Vec<Value> {
    rows.into_iter().map(db::decorate).collect()
}
async fn table(state: &AppState, sql: &str) -> Result<Vec<Value>, Error> {
    Ok(decorated(db::rows(&state.pool, sql, json!({})).await?))
}
fn page_response(
    state: &AppState,
    name: &str,
    context: Value,
    path: &str,
    q: &Value,
) -> ResponseResult {
    Ok(Html(views::render(state, name, context, path, q)?).into_response())
}

pub async fn dispatch(State(state): State<AppState>, request: Request<Body>) -> Response {
    let private_whatsapp = request.uri().path().contains("/admin/whatsapp");
    let mut response = match dispatch_inner(state, request).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    };
    if private_whatsapp {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
        response
            .headers_mut()
            .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    }
    response
}
async fn dispatch_inner(state: AppState, request: Request) -> ResponseResult {
    let method = request.method().clone();
    let raw_path = request.uri().path().to_owned();
    let path = if !state.config.root_path.is_empty() {
        raw_path
            .strip_prefix(&state.config.root_path)
            .filter(|p| p.is_empty() || p.starts_with('/'))
            .unwrap_or(&raw_path)
    } else {
        &raw_path
    };
    let path = if path.is_empty() { "/" } else { path }.trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };
    let query_map: HashMap<String, String> =
        serde_urlencoded::from_str(request.uri().query().unwrap_or(""))
            .map_err(|_| Error::bad("Query tidak valid"))?;
    let query = json!(query_map);
    let mut headers = request.headers().clone();
    headers.remove("x-simetri-peer");
    if let Some(axum::extract::ConnectInfo(peer)) = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    {
        headers.insert("x-simetri-peer", peer.ip().to_string().parse().unwrap());
    }
    if path == "/healthz" && method == Method::GET {
        return Ok(Json(json!({"status":"ok","backend":"rust-axum"})).into_response());
    }
    if path == "/readyz" && method == Method::GET {
        sqlx::query("SELECT 1").execute(&state.pool).await?;
        return Ok(Json(json!({"status":"ok"})).into_response());
    }
    if path == "/api/whatsapp" {
        if state.config.wa_mode != "gateway" {
            return Err(Error::missing());
        }
        if method == Method::GET {
            return Ok(
                Json(json!({"status":"ok","message":"SIMETRI WhatsApp webhook aktif"}))
                    .into_response(),
            );
        }
        if method != Method::POST {
            return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
        }
        let bytes = axum::body::to_bytes(request.into_body(), 50 * 1024 * 1024)
            .await
            .map_err(|_| Error::bad("Payload terlalu besar"))?;
        let payload: Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::bad("JSON tidak valid"))?;
        return crate::messaging::webhook(&state, payload, &headers).await;
    }
    if path == "/" && method == Method::GET {
        return Ok(redirect(&state.config.url("/kronologi")));
    }
    if ["/auth/google", "/oauthcallback", "/logout"].contains(&path) {
        if method != Method::GET {
            return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
        }
        return auth::handle(&state, path, &query, &headers).await;
    }
    if path == "/login" && method == Method::GET {
        return page_response(&state, "login.html", json!({}), path, &query);
    }
    let Some(user) = auth::current_user(&state, &headers).await? else {
        let target = state.config.url("/login");
        if path.starts_with("/api/") {
            return Ok((
                StatusCode::UNAUTHORIZED,
                Json(json!({"status":"error","reply":"Silakan login"})),
            )
                .into_response());
        }
        let mut response = redirect(&target);
        if hx(&headers) {
            response
                .headers_mut()
                .insert("HX-Redirect", target.parse().unwrap());
        }
        return Ok(response);
    };
    if path == "/admin/whatsapp" || path.starts_with("/admin/whatsapp/") {
        admin(&user)?;
        if method == Method::GET {
            return match path {
                "/admin/whatsapp" => page_response(
                    &state,
                    "admin/whatsapp.html",
                    json!({"user":user,"wa_mode":state.config.wa_mode,"action_token":state.whatsapp.action_token}),
                    path,
                    &query,
                ),
                "/admin/whatsapp/status" => {
                    Ok(Json(state.whatsapp.snapshot(&state.config.wa_mode).await).into_response())
                }
                "/admin/whatsapp/qr" => match state.whatsapp.qr_svg().await? {
                    Some(svg) => {
                        Ok(([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response())
                    }
                    None => Err(Error::missing()),
                },
                _ => Err(Error::missing()),
            };
        }
        if method != Method::POST {
            return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
        }
        if state.config.wa_mode != "native" {
            return Err(Error::bad(
                "Aktifkan WA_MODE=native untuk mengelola koneksi langsung",
            ));
        }
        if !matches!(
            path,
            "/admin/whatsapp/start" | "/admin/whatsapp/stop" | "/admin/whatsapp/logout"
        ) {
            return Err(Error::missing());
        }
        let form = parse_form(request, &state).await?;
        use subtle::ConstantTimeEq;
        if !bool::from(
            state
                .whatsapp
                .action_token
                .as_bytes()
                .ct_eq(form.text("action_token").as_bytes()),
        ) {
            return Err(Error::forbidden());
        }
        match path {
            "/admin/whatsapp/start" => state.whatsapp.start(&state).await?,
            "/admin/whatsapp/stop" => state.whatsapp.stop().await?,
            "/admin/whatsapp/logout" => state.whatsapp.logout(&state).await?,
            _ => unreachable!(),
        }
        return Ok(redirect(&state.config.url("/admin/whatsapp")));
    }
    if path == "/api/chatbot" {
        if method != Method::POST {
            return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
        }
        let bytes = axum::body::to_bytes(request.into_body(), 64 * 1024)
            .await
            .map_err(|_| Error::bad("Pesan terlalu besar"))?;
        let input = serde_json::from_slice(&bytes).map_err(|_| Error::bad("JSON tidak valid"))?;
        return Ok(Json(crate::chatbot::chat(&state, &user, input).await?).into_response());
    }
    if method == Method::GET {
        return get_page(&state, path, &query, &user, &headers).await;
    }
    if method != Method::POST && method != Method::DELETE {
        return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let form = if method == Method::POST {
        parse_form(request, &state).await?
    } else {
        FormData::default()
    };
    mutate(&state, path, &query, &user, &headers, &method, form).await
}

async fn get_page(s: &AppState, path: &str, q: &Value, u: &Value, h: &HeaderMap) -> ResponseResult {
    let a = args(q, u);
    let mut c = json!({"user":u});
    match path {
        "/kronologi" => {
            let docs=decorated(db::rows(&s.pool,&format!("SELECT d.* FROM dokumen_perencanaans d WHERE {} ORDER BY d.is_default DESC,d.nama",db::DOCUMENT_SCOPE),a.clone()).await?);
            let selected = if q.get("dokumen_id").is_none() {
                default_document(&docs)
            } else {
                int_query(q, "dokumen_id", 0)
            };
            let mut a = a;
            a["dokumen_id"] = json!(selected);
            let filter = format!(
                "FROM kejadians k JOIN dokumen_perencanaans d ON d.id=k.dokumen_id WHERE {} AND (($1->>'dokumen_id')::integer=0 OR k.dokumen_id=($1->>'dokumen_id')::integer) AND (coalesce($1->>'jenis','')='' OR k.jenis_kejadian=$1->>'jenis') AND (coalesce($1->>'q','')='' OR concat_ws(' ',k.judul_kejadian,k.uraian_kronologi,k.hasil_pembahasan,k.pihak_pengusul) ILIKE '%'||($1->>'q')||'%')",
                db::DOCUMENT_SCOPE
            );
            let total = db::one(
                &s.pool,
                &format!("SELECT count(*) AS total {filter}"),
                a.clone(),
            )
            .await?["total"]
                .as_i64()
                .unwrap_or(0);
            let pages = ((total + 19) / 20).max(1);
            let page = int_query(q, "page", 1).clamp(1, pages);
            let list=decorated(db::rows(&s.pool,&format!("SELECT k.*,coalesce((SELECT jsonb_agg(to_jsonb(l)) FROM lampiran_kejadians l WHERE l.kejadian_id=k.id),'[]'::jsonb) AS lampiran {filter} ORDER BY k.tanggal_kejadian DESC,k.id DESC LIMIT 20 OFFSET {}",(page-1)*20),a).await?).into_iter().map(decorate_attachments).collect::<Vec<_>>();
            c["dokumen_list"] = json!(docs);
            c["dokumen_map"] = as_map(&docs, "id", None);
            c["kejadian_list"] = json!(list);
            c["jenis_list"] =
                json!(table(s, "SELECT * FROM master_jenis_kejadians ORDER BY urutan").await?);
            c["bidang_list"] = json!(table(s, "SELECT * FROM master_bidangs ORDER BY nama").await?);
            c["current_dokumen_id"] = if selected > 0 {
                json!(selected)
            } else {
                Value::Null
            };
            c["current_jenis"] = json!(db::text(q, "jenis"));
            c["current_q"] = json!(db::text(q, "q"));
            c["page"] = json!(page);
            c["total_pages"] = json!(pages);
            c["total"] = json!(total);
            c["title"] = json!("Kronologi Kejadian");
            return page_response(
                s,
                if hx(h) {
                    "partials/timeline_list.html"
                } else {
                    "kronologi/index.html"
                },
                c,
                path,
                q,
            );
        }
        "/dokumen" => {
            let docs=decorated(db::rows(&s.pool,"SELECT d.*,(SELECT count(*) FROM kejadians k WHERE k.dokumen_id=d.id) AS kejadian_count FROM dokumen_perencanaans d WHERE (($1->>'role')!='user_opd' OR d.opd_id IS NULL OR d.opd_id=($1->>'opd_id')::integer) AND (coalesce($1->>'jenis','')='' OR d.jenis=$1->>'jenis') AND (coalesce($1->>'tahun','')='' OR (($1->>'tahun')::integer BETWEEN d.tahun_awal AND d.tahun_akhir)) AND (coalesce($1->>'cakupan','all') NOT IN ('kota','opd') OR ($1->>'role')='user_opd' OR (($1->>'cakupan')='kota' AND d.opd_id IS NULL) OR (($1->>'cakupan')='opd' AND d.opd_id IS NOT NULL)) ORDER BY d.is_default DESC,d.id DESC",a).await?);
            let opds = table(s, "SELECT * FROM ta_opd WHERE aktif=1 ORDER BY nama_pd").await?;
            c["dokumen_list"] = json!(docs);
            c["kejadian_counts"] = as_map(&docs, "id", Some("kejadian_count"));
            c["opd_map"] = as_map(&opds, "id_sub_pd", Some("nama_pd"));
            c["opd_list"] = json!(opds);
            c["jenis_list"] = db::constants("JENIS_DOKUMEN");
            c["current_jenis"] = json!(db::text(q, "jenis"));
            c["current_tahun"] = json!(db::text(q, "tahun"));
            c["current_cakupan"] = json!(if db::text(q, "cakupan").is_empty() {
                "all"
            } else {
                db::text(q, "cakupan")
            });
            return page_response(s, "kronologi/dokumen.html", c, path, q);
        }
        "/arsip" => {
            let filter = "FROM surat s WHERE (coalesce($1->>'jenis','')='' OR s.jenis_surat=$1->>'jenis') AND (coalesce($1->>'q','')='' OR concat_ws(' ',s.nomor_surat,s.pihak,s.perihal,s.keterangan) ILIKE '%'||($1->>'q')||'%')";
            let total = db::one(
                &s.pool,
                &format!("SELECT count(*) AS total {filter}"),
                a.clone(),
            )
            .await?["total"]
                .as_i64()
                .unwrap_or(0);
            let pages = ((total + 19) / 20).max(1);
            let page = int_query(q, "page", 1).clamp(1, pages);
            let list=decorated(db::rows(&s.pool,&format!("SELECT s.*,coalesce((SELECT jsonb_agg(to_jsonb(t)) FROM attachment_surat t WHERE t.surat_id=s.id),'[]'::jsonb) AS attachments {filter} ORDER BY s.tanggal_surat DESC,s.id DESC LIMIT 20 OFFSET {}",(page-1)*20),a).await?).into_iter().map(decorate_attachments).collect::<Vec<_>>();
            c["surat_list"] = json!(list);
            c["jenis_list"] = db::constants("JENIS_SURAT");
            c["warna"] = db::constants("WARNA_JENIS_SURAT");
            c["current_jenis"] = json!(db::text(q, "jenis"));
            c["current_q"] = json!(db::text(q, "q"));
            c["page"] = json!(page);
            c["total_pages"] = json!(pages);
            c["total"] = json!(total);
            c["stats"]=db::one(&s.pool,"SELECT count(*) AS total,count(*) FILTER (WHERE jenis_surat='Surat Masuk') AS masuk,count(*) FILTER (WHERE jenis_surat='Surat Keluar') AS keluar FROM surat",json!({})).await?;
            c["title"] = json!("Arsip Surat");
            return page_response(
                s,
                if hx(h) {
                    "partials/surat_table.html"
                } else {
                    "arsip/index.html"
                },
                c,
                path,
                q,
            );
        }
        "/agenda" => return agenda_page(s, path, q, u).await,
        "/admin/users" => {
            admin(u)?;
            let users = table(s, "SELECT * FROM users ORDER BY id DESC").await?;
            let opds = table(s, "SELECT * FROM ta_opd WHERE aktif=1 ORDER BY nama_pd").await?;
            let fields = table(s, "SELECT * FROM master_bidangs ORDER BY nama").await?;
            c["users"] = json!(users);
            c["opd_map"] = as_map(&opds, "id_sub_pd", Some("nama_pd"));
            c["bidang_map"] = as_map(&fields, "kode", Some("nama"));
            c["opd_list"] = json!(opds);
            c["bidang_list"] = json!(fields);
            return page_response(s, "admin/users.html", c, path, q);
        }
        "/admin/audit" => {
            admin(u)?;
            let limit = int_query(q, "limit", 25).clamp(10, 100);
            let filter = "FROM audit_logs WHERE (coalesce($1->>'action','')='' OR action=$1->>'action') AND (coalesce($1->>'entity','')='' OR entity=$1->>'entity')";
            let total = db::one(
                &s.pool,
                &format!("SELECT count(*) AS n {filter}"),
                q.clone(),
            )
            .await?["n"]
                .as_i64()
                .unwrap_or(0);
            let pages = ((total + limit - 1) / limit).max(1);
            let page = int_query(q, "page", 1).clamp(1, pages);
            c["logs"] = json!(
                table_args(
                    s,
                    &format!(
                        "SELECT * {filter} ORDER BY id DESC LIMIT {limit} OFFSET {}",
                        (page - 1) * limit
                    ),
                    q.clone()
                )
                .await?
            );
            c["current_action"] = json!(db::text(q, "action"));
            c["current_entity"] = json!(db::text(q, "entity"));
            c["page"] = json!(page);
            c["total_pages"] = json!(pages);
            c["total_logs"] = json!(total);
            c["limit"] = json!(limit);
            return page_response(s, "admin/audit.html", c, path, q);
        }
        "/chatbot" => {
            c["stats"] = crate::chatbot::stats(s, u).await?;
            c["gemini_model"] = json!(s.config.gemini_model);
            c["title"] = json!("Chatbot SIMETRI");
            return page_response(s, "chatbot/index.html", c, path, q);
        }
        "/pagu" => return pagu_page(s, path, q, u, h, None).await,
        _ => {}
    }
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    if parts.first() == Some(&"pagu") && parts.get(1) == Some(&"opd") && parts.len() == 3 {
        return pagu_page(s, path, q, u, h, Some(parse_id(parts[2])?)).await;
    }
    if parts.len() >= 2 && parts[0] == "kronologi" && parts[1] == "detail" && parts.len() == 3 {
        let mut k = db::get(&s.pool, "kejadians", parse_id(parts[2])?).await?;
        let d = document_access(s, u, k["dokumen_id"].as_i64().unwrap_or(0)).await?;
        k["lampiran"] = json!(
            table_args(
                s,
                "SELECT * FROM lampiran_kejadians WHERE kejadian_id=($1->>'id')::integer",
                json!({"id":db::id(&k)})
            )
            .await?
        );
        c["creator"] = if let Some(id) = k["created_by_id"].as_i64() {
            db::get(&s.pool, "users", id)
                .await
                .ok()
                .map(db::decorate)
                .unwrap_or_default()
        } else {
            Value::Null
        };
        c["kejadian"] = decorate_attachments(db::decorate(k));
        c["dokumen"] = db::decorate(d);
        return page_response(s, "kronologi/detail.html", c, path, q);
    }
    if parts.len() >= 2 && parts[1] == "form" && parts.len() <= 3 {
        return form_page(s, path, q, u, &parts).await;
    }
    Err(Error::missing())
}
async fn table_args(s: &AppState, sql: &str, a: Value) -> Result<Vec<Value>, Error> {
    Ok(decorated(db::rows(&s.pool, sql, a).await?))
}
fn default_document(docs: &[Value]) -> i64 {
    docs.iter()
        .find(|d| d["is_default"] == true)
        .or_else(|| {
            docs.iter().find(|d| {
                d["status"] == "dalam proses"
                    && ["RKPD", "Perubahan RKPD", "RPJMD"].contains(&db::text(d, "jenis"))
            })
        })
        .or_else(|| docs.iter().find(|d| d["status"] == "dalam proses"))
        .or_else(|| docs.first())
        .map(db::id)
        .unwrap_or(0)
}
fn decorate_attachments(mut v: Value) -> Value {
    for name in ["attachments", "lampiran", "foto_list"] {
        if let Some(list) = v[name].as_array_mut() {
            for x in list {
                *x = db::decorate(x.take());
            }
        }
    }
    v
}
fn parse_id(s: &str) -> Result<i64, Error> {
    s.parse().ok().filter(|i| *i > 0).ok_or_else(Error::missing)
}
async fn agenda_page(s: &AppState, path: &str, q: &Value, u: &Value) -> ResponseResult {
    let today = db::now().date();
    let date = NaiveDate::parse_from_str(&format!("{}-01", db::text(q, "bulan")), "%Y-%m-%d")
        .ok()
        .filter(|d| d.year() >= 1 && d.year() < 9999)
        .unwrap_or_else(|| today.with_day(1).unwrap());
    let next = if date.month() == 12 {
        NaiveDate::from_ymd_opt(date.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1)
    }
    .unwrap();
    let prev = date.pred_opt().unwrap().with_day(1).unwrap();
    let days = (next - date).num_days();
    let list=table_args(s,"SELECT * FROM agenda WHERE tanggal>=($1->>'start')::date AND tanggal<($1->>'end')::date ORDER BY tanggal,jam_mulai,id",json!({"start":date,"end":next})).await?;
    let mut by_date = serde_json::Map::new();
    for item in &list {
        by_date
            .entry(db::text(item, "tanggal").to_owned())
            .or_insert(json!([]))
            .as_array_mut()
            .unwrap()
            .push(item.clone());
    }
    let c = json!({"user":u,"title":"Agenda Kegiatan","agenda_list":list,"agenda_per_tanggal":by_date,"warna":db::constants("WARNA_KATEGORI_AGENDA"),"kategori_list":db::constants("KATEGORI_AGENDA"),"stats":{"total":list.len(),"rapat":list.iter().filter(|a|a["kategori"]=="Rapat").count(),"undangan":list.iter().filter(|a|a["kategori"]=="Undangan").count(),"akan_datang":list.iter().filter(|a|db::text(a,"tanggal")>=today.to_string().as_str()).count()},"surat_list":table(s,"SELECT * FROM surat ORDER BY tanggal_surat DESC LIMIT 100").await?,"current_year":date.year(),"current_month":date.month(),"ym":date.format("%Y-%m").to_string(),"days_in_month":days,"first_day_weekday":date.weekday().num_days_from_monday(),"prev_ym":prev.format("%Y-%m").to_string(),"next_ym":next.format("%Y-%m").to_string(),"today":views::date_parts(&today.to_string())});
    page_response(s, "agenda/index.html", c, path, q)
}
async fn form_page(
    s: &AppState,
    path: &str,
    q: &Value,
    u: &Value,
    parts: &[&str],
) -> ResponseResult {
    let module = parts[0];
    let target = if parts.len() == 3 {
        Some(parse_id(parts[2])?)
    } else {
        db::text(q, "id").parse::<i64>().ok()
    };
    let table_name = match module {
        "kronologi" => "kejadians",
        "arsip" => "surat",
        "agenda" => "agenda",
        "pagu" => "rincian_anggaran",
        _ => return Err(Error::missing()),
    };
    let mut record = match target {
        Some(id) => db::decorate(db::get(&s.pool, table_name, id).await?),
        None => Value::Null,
    };
    let mut c = json!({"user":u});
    match module {
        "kronologi" => {
            if !record.is_null() {
                document_access(s, u, record["dokumen_id"].as_i64().unwrap_or(0)).await?;
                record["lampiran"] = json!(
                    table_args(
                        s,
                        "SELECT * FROM lampiran_kejadians WHERE kejadian_id=($1->>'id')::integer",
                        json!({"id":target})
                    )
                    .await?
                );
            }
            let docs=table_args(s,&format!("SELECT d.* FROM dokumen_perencanaans d WHERE {} ORDER BY d.is_default DESC,d.nama",db::DOCUMENT_SCOPE),args(q,u)).await?;
            let fields = table(s, "SELECT * FROM master_bidangs ORDER BY nama").await?;
            let default_bidang = if u["role"] == "user_opd" {
                db::text(&u["opd"], "nama_pd").to_owned()
            } else {
                fields
                    .iter()
                    .find(|b| b["kode"] == u["bidang"] || b["nama"] == u["bidang"])
                    .map(|b| db::text(b, "nama").to_owned())
                    .unwrap_or_else(|| db::text(u, "bidang").to_owned())
            };
            c["kejadian"] = decorate_attachments(record);
            c["default_dokumen_id"] = json!(int_query(q, "dokumen_id", default_document(&docs)));
            c["dokumen_list"] = json!(docs);
            c["jenis_list"] =
                json!(table(s, "SELECT * FROM master_jenis_kejadians ORDER BY urutan").await?);
            c["bidang_list"] = json!(fields);
            c["default_tanggal"] = json!(db::now().format("%Y-%m-%d").to_string());
            c["default_waktu"] = json!(db::now().format("%H:%M").to_string());
            c["default_datetime"] = json!(db::now().format("%Y-%m-%dT%H:%M").to_string());
            c["default_bidang"] = json!(default_bidang);
            c["user_opd_nama"] = json!(db::text(&u["opd"], "nama_pd"));
            page_response(s, "kronologi/form.html", c, path, q)
        }
        "arsip" => {
            c["surat"] = record;
            c["attachments"] = json!(if let Some(id) = target {
                table_args(
                    s,
                    "SELECT * FROM attachment_surat WHERE surat_id=($1->>'id')::integer",
                    json!({"id":id}),
                )
                .await?
            } else {
                vec![]
            });
            c["jenis_list"] = db::constants("JENIS_SURAT");
            c["today_str"] = json!(db::now().date());
            page_response(s, "arsip/form.html", c, path, q)
        }
        "agenda" => {
            c["agenda"] = record;
            c["kategori_list"] = db::constants("KATEGORI_AGENDA");
            c["surat_list"] = json!(
                table(
                    s,
                    "SELECT * FROM surat ORDER BY tanggal_surat DESC LIMIT 200"
                )
                .await?
            );
            c["bidang_list"] = json!(table(s, "SELECT * FROM master_bidangs ORDER BY id").await?);
            page_response(s, "agenda/form.html", c, path, q)
        }
        "pagu" => {
            if !record.is_null() {
                opd_access(u, &record["id_pd"])?;
            }
            let id_pd = if !record.is_null() {
                record["id_pd"].as_i64().unwrap_or(0)
            } else if u["role"] == "user_opd" {
                u["opd_id"].as_i64().unwrap_or(0)
            } else {
                int_query(q, "id_pd", 0)
            };
            c["selected_id_kategori"] = if record.is_null() {
                json!(int_query(q, "id_kategori", 0))
            } else {
                record["id_kategori"].clone()
            };
            c["rincian"] = record;
            c["selected_id_pd"] = json!(id_pd);
            c["current_opd"] = if id_pd > 0 {
                db::get(&s.pool, "ta_opd", id_pd).await?
            } else {
                Value::Null
            };
            c["opds"] = json!(
                table(
                    s,
                    "SELECT * FROM ta_opd WHERE is_pd=1 AND aktif=1 ORDER BY nama_pd"
                )
                .await?
            );
            c["kategoris"] =
                json!(table(s, "SELECT * FROM kategori_belanja ORDER BY nomor,id").await?);
            page_response(s, "pagu/form_modal.html", c, path, q)
        }
        _ => Err(Error::missing()),
    }
}
async fn pagu_page(
    s: &AppState,
    path: &str,
    q: &Value,
    u: &Value,
    _h: &HeaderMap,
    pd: Option<i64>,
) -> ResponseResult {
    let cats = table(s, "SELECT * FROM kategori_belanja ORDER BY nomor,id").await?;
    let opds = table(
        s,
        "SELECT * FROM ta_opd WHERE is_pd=1 AND aktif=1 ORDER BY kode",
    )
    .await?;
    let mut c = json!({"user":u,"all_kategoris":cats,"all_opds":opds,"title":"Penyusunan Pagu"});
    if let Some(id_pd) = pd {
        let opd = db::get(&s.pool, "ta_opd", id_pd).await?;
        let mut a = q.clone();
        a["id_pd"] = json!(id_pd);
        let filter = "FROM rincian_anggaran r WHERE r.id_pd=($1->>'id_pd')::integer AND (coalesce($1->>'id_kategori','')='' OR r.id_kategori=($1->>'id_kategori')::integer) AND (coalesce($1->>'q','')='' OR concat_ws(' ',r.uraian,r.uraian_belanja,r.tags) ILIKE '%'||($1->>'q')||'%')";
        let total = db::one(
            &s.pool,
            &format!("SELECT count(*) AS n {filter}"),
            a.clone(),
        )
        .await?["n"]
            .as_i64()
            .unwrap_or(0);
        let pages = ((total + 19) / 20).max(1);
        let page = int_query(q, "page", 1).clamp(1, pages);
        let mut list=table_args(s,&format!("SELECT r.*,(SELECT to_jsonb(k) FROM kategori_belanja k WHERE k.id=r.id_kategori) AS kategori_rel,(SELECT to_jsonb(o) FROM ta_opd o WHERE o.id_sub_pd=r.id_pd) AS opd {filter} ORDER BY r.id DESC LIMIT 20 OFFSET {}",(page-1)*20),a.clone()).await?;
        for r in &mut list {
            r["kategori_rel"] = db::decorate(r["kategori_rel"].take());
        }
        c["opd_summary"]=db::one(&s.pool,"SELECT coalesce(sum(anggaran),0) AS total_anggaran,count(*) AS total_items,count(DISTINCT id_kategori) AS kategori_count FROM rincian_anggaran WHERE id_pd=($1->>'id_pd')::integer",a).await?;
        let sum = list
            .iter()
            .map(|v| {
                v["anggaran"]
                    .to_string()
                    .parse::<rust_decimal::Decimal>()
                    .unwrap_or_default()
            })
            .sum::<rust_decimal::Decimal>();
        c["page_total"] = json!(sum.to_string());
        c["opd"] = opd;
        c["rincian_items"] = json!(list);
        c["total_rincian"] = json!(total);
        c["total_pages"] = json!(pages);
        c["current_page"] = json!(page);
        c["id_kategori"] = db::text(q, "id_kategori")
            .parse::<i64>()
            .map(|x| json!(x))
            .unwrap_or_default();
        c["q"] = json!(db::text(q, "q"));
        return page_response(s, "pagu/detail_opd.html", c, path, q);
    }
    let selected_cats = cats
        .iter()
        .filter(|k| {
            db::text(q, "jenis").is_empty() || q["jenis"] == "ALL" || k["jenis"] == q["jenis"]
        })
        .cloned()
        .collect::<Vec<_>>();
    let term = db::text(q, "q_opd").to_lowercase();
    let selected_opds = opds
        .iter()
        .filter(|o| {
            term.is_empty()
                || format!("{} {}", db::text(o, "nama_pd"), db::text(o, "kode"))
                    .to_lowercase()
                    .contains(&term)
        })
        .cloned()
        .collect::<Vec<_>>();
    let agg=table(s,"SELECT id_pd,id_kategori,coalesce(sum(anggaran),0) AS total,count(*) AS count FROM rincian_anggaran GROUP BY id_pd,id_kategori").await?;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    let mut matrix = json!({});
    let mut pd_totals: HashMap<String, Decimal> = HashMap::new();
    let mut kat_totals: HashMap<String, Decimal> = HashMap::new();
    let mut pd_counts: HashMap<String, i64> = HashMap::new();
    let mut kat_counts: HashMap<String, i64> = HashMap::new();
    let mut grand = Decimal::ZERO;
    let mut count = 0;
    for row in agg {
        if row["id_pd"].is_null() || row["id_kategori"].is_null() {
            continue;
        }
        let pd = row["id_pd"].to_string();
        let kat = row["id_kategori"].to_string();
        let total = Decimal::from_str(&row["total"].to_string()).unwrap_or_default();
        let n = row["count"].as_i64().unwrap_or(0);
        if matrix.get(&pd).is_none() {
            matrix[&pd] = json!({});
        }
        matrix[&pd][&kat] = json!({"total":total.to_string(),"count":n});
        *pd_totals.entry(pd.clone()).or_default() += total;
        *kat_totals.entry(kat.clone()).or_default() += total;
        *pd_counts.entry(pd).or_default() += n;
        *kat_counts.entry(kat).or_default() += n;
        grand += total;
        count += n;
    }
    let mut all_jenis = cats
        .iter()
        .filter_map(|k| k["jenis"].as_str())
        .collect::<Vec<_>>();
    all_jenis.sort();
    all_jenis.dedup();
    let summary=db::one(&s.pool,"SELECT count(*) AS total_all_records,coalesce(sum(anggaran),0) AS total_all_anggaran FROM rincian_anggaran",json!({})).await?;
    c["matrix_data"] = json!({"opd_list":selected_opds,"kategori_list":selected_cats,"matrix":matrix,"pd_totals":pd_totals.iter().map(|(k,v)|(k.clone(),json!(v.to_string()))).collect::<serde_json::Map<_,_>>(),"kat_totals":kat_totals.iter().map(|(k,v)|(k.clone(),json!(v.to_string()))).collect::<serde_json::Map<_,_>>(),"pd_counts":pd_counts,"kat_counts":kat_counts,"grand_total":grand.to_string(),"grand_count":count,"total_all_records":summary["total_all_records"],"total_all_anggaran":summary["total_all_anggaran"],"all_jenis":all_jenis,"current_jenis":if db::text(q,"jenis").is_empty(){"ALL"}else{db::text(q,"jenis")},"q_opd":db::text(q,"q_opd")});
    page_response(s, "pagu/index.html", c, path, q)
}
fn require_fields(form: &FormData, names: &[&str]) -> Result<(), Error> {
    for k in names {
        if form.text(k).is_empty() {
            return Err(Error::bad(&format!("Kolom {k} wajib diisi")));
        }
    }
    Ok(())
}
fn valid_choice(value: &str, constant: &str) -> Result<(), Error> {
    if db::constants(constant)
        .as_array()
        .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(value)))
    {
        Ok(())
    } else {
        Err(Error::bad("Pilihan tidak valid"))
    }
}
fn copy_fields(record: &mut Value, form: &FormData, names: &[&str]) {
    for name in names {
        if form.fields.contains_key(*name) {
            record[*name] = json!(form.text(name));
        }
    }
}
async fn base_record(
    s: &AppState,
    table: &str,
    form: &FormData,
    u: &Value,
) -> Result<Value, Error> {
    let mut record = if let Some(id) = form.int("id") {
        db::get(&s.pool, table, id).await?
    } else {
        let mut r = db::defaults(table);
        if r.get("created_by_id").is_some() {
            r["created_by_id"] = u["id"].clone();
        }
        r
    };
    if record.get("updated_at").is_some() {
        record["updated_at"] = json!(db::now());
    }
    Ok(record)
}
async fn mutate(
    s: &AppState,
    path: &str,
    _q: &Value,
    u: &Value,
    h: &HeaderMap,
    method: &Method,
    form: FormData,
) -> ResponseResult {
    if method == Method::POST {
        match path {
            "/dokumen/simpan" => {
                bidang(u)?;
                require_fields(&form, &["nama", "jenis", "tahun_awal", "tahun_akhir"])?;
                valid_choice(form.text("jenis"), "JENIS_DOKUMEN")?;
                let mut r = base_record(s, "dokumen_perencanaans", &form, u).await?;
                copy_fields(&mut r, &form, &["nama", "jenis", "status", "deskripsi"]);
                r["alias"] = json!(form.text("alias").to_lowercase());
                let first = form
                    .int("tahun_awal")
                    .ok_or_else(|| Error::bad("Tahun tidak valid"))?;
                let last = form
                    .int("tahun_akhir")
                    .ok_or_else(|| Error::bad("Tahun tidak valid"))?;
                if first > last || last > 9999 {
                    return Err(Error::bad("Rentang tahun tidak valid"));
                }
                r["tahun_awal"] = json!(first);
                r["tahun_akhir"] = json!(last);
                r["tahun_rencana"] = json!(form.int("tahun_rencana").unwrap_or(first));
                r["opd_id"] = json!(form.int("opd_id"));
                r["is_active"] = json!(form.boolean("is_active"));
                r["is_default"] = json!(form.boolean("is_default"));
                db::save_audited(&s.pool, "dokumen_perencanaans", &r, u, "dokumen", h).await?;
                return Ok(redirect(&s.config.url("/dokumen")));
            }
            "/admin/users/simpan" => {
                admin(u)?;
                require_fields(&form, &["email", "role"])?;
                if !["admin", "user_bidang", "user_opd"].contains(&form.text("role")) {
                    return Err(Error::bad("Peran tidak valid"));
                }
                let mut r = base_record(s, "users", &form, u).await?;
                if db::id(&r) == db::id(u)
                    && (!form.boolean("is_active") || form.text("role") != "admin")
                {
                    return Err(Error::bad(
                        "Akun admin sendiri harus tetap aktif sebagai admin",
                    ));
                }
                copy_fields(&mut r, &form, &["name", "no_hp", "role"]);
                r["email"] = json!(form.text("email").to_lowercase());
                if !form.text("email").contains('@') {
                    return Err(Error::bad("Email tidak valid"));
                }
                r["bidang"] = json!(if form.text("role") == "user_opd" {
                    ""
                } else {
                    form.text("bidang")
                });
                r["opd_id"] = if form.text("role") == "user_opd" {
                    json!(form.int("opd_id"))
                } else {
                    Value::Null
                };
                r["is_active"] = json!(form.boolean("is_active"));
                db::save_audited(&s.pool, "users", &r, u, "user", h).await?;
                return Ok(redirect(&s.config.url("/admin/users")));
            }
            "/arsip/save" => {
                require_fields(
                    &form,
                    &[
                        "jenis_surat",
                        "nomor_surat",
                        "tanggal_surat",
                        "pihak",
                        "perihal",
                    ],
                )?;
                valid_choice(form.text("jenis_surat"), "JENIS_SURAT")?;
                NaiveDate::parse_from_str(form.text("tanggal_surat"), "%Y-%m-%d")
                    .map_err(|_| Error::bad("Tanggal surat tidak valid"))?;
                let mut r = base_record(s, "surat", &form, u).await?;
                copy_fields(
                    &mut r,
                    &form,
                    &[
                        "jenis_surat",
                        "nomor_surat",
                        "tanggal_surat",
                        "pihak",
                        "perihal",
                        "keterangan",
                    ],
                );
                save_with_attachments(s, "surat", &r, u, h, &form, "surat").await?;
                return Ok(trigger("refreshSurat"));
            }
            "/agenda/save" => {
                require_fields(&form, &["judul", "kategori", "tanggal"])?;
                valid_choice(form.text("kategori"), "KATEGORI_AGENDA")?;
                let date = NaiveDate::parse_from_str(form.text("tanggal"), "%Y-%m-%d")
                    .map_err(|_| Error::bad("Tanggal agenda tidak valid"))?;
                let mut r = base_record(s, "agenda", &form, u).await?;
                copy_fields(
                    &mut r,
                    &form,
                    &[
                        "judul",
                        "kategori",
                        "tanggal",
                        "jam_mulai",
                        "jam_selesai",
                        "tempat",
                        "bidang",
                        "keterangan",
                    ],
                );
                r["surat_id"] = json!(form.int("surat_id"));
                db::save_audited(&s.pool, "agenda", &r, u, "agenda", h).await?;
                let url = s
                    .config
                    .url(&format!("/agenda?bulan={}&saved=1", date.format("%Y-%m")));
                let mut response = trigger("refreshAgenda");
                response
                    .headers_mut()
                    .insert("HX-Redirect", url.parse().unwrap());
                return Ok(response);
            }
            "/kronologi/save" => {
                require_fields(&form, &["dokumen_id", "judul_kejadian", "jenis_kejadian"])?;
                let mut r = base_record(s, "kejadians", &form, u).await?;
                if db::id(&r) > 0 {
                    document_access(s, u, r["dokumen_id"].as_i64().unwrap_or(0)).await?;
                }
                let doc = form
                    .int("dokumen_id")
                    .ok_or_else(|| Error::bad("Dokumen tidak valid"))?;
                document_access(s, u, doc).await?;
                r["dokumen_id"] = json!(doc);
                copy_fields(
                    &mut r,
                    &form,
                    &[
                        "waktu_selesai",
                        "lokasi",
                        "jenis_kejadian",
                        "judul_kejadian",
                        "uraian_kronologi",
                        "pihak_pengusul",
                        "hasil_pembahasan",
                        "dasar_dokumen_keputusan",
                        "perubahan_indikator_target",
                        "perubahan_pagu",
                        "program_kegiatan_terkait",
                        "bidang_pj",
                    ],
                );
                let raw = if form.text("waktu_kejadian").is_empty() {
                    form.text("tanggal_kejadian")
                } else {
                    form.text("waktu_kejadian")
                };
                let dt = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M")
                    .or_else(|_| {
                        NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                            .map(|d| d.and_hms_opt(0, 0, 0).unwrap())
                    })
                    .map_err(|_| Error::bad("Tanggal kejadian tidak valid"))?;
                r["tanggal_kejadian"] = json!(dt);
                r["waktu_mulai"] = json!(dt.format("%H:%M").to_string());
                if u["role"] == "user_opd" {
                    r["bidang_pj"] = json!(db::text(&u["opd"], "nama_pd"));
                } else if db::text(&r, "bidang_pj").is_empty() {
                    let fields = table(s, "SELECT * FROM master_bidangs").await?;
                    r["bidang_pj"] = json!(
                        fields
                            .iter()
                            .find(|b| b["kode"] == u["bidang"] || b["nama"] == u["bidang"])
                            .map(|b| db::text(b, "nama"))
                            .unwrap_or(db::text(u, "bidang"))
                    );
                }
                save_with_attachments(s, "kejadians", &r, u, h, &form, "kejadian").await?;
                return Ok(trigger("refreshTimeline"));
            }
            "/pagu/save" => {
                require_fields(&form, &["id_kategori", "uraian", "anggaran"])?;
                let mut r = base_record(s, "rincian_anggaran", &form, u).await?;
                if db::id(&r) > 0 {
                    opd_access(u, &r["id_pd"])?;
                }
                let pd = if u["role"] == "user_opd" {
                    u["opd_id"].as_i64()
                } else {
                    form.int("id_pd")
                }
                .ok_or_else(Error::forbidden)?;
                r["id_pd"] = json!(pd);
                r["id_kategori"] = json!(
                    form.int("id_kategori")
                        .ok_or_else(|| Error::bad("Kategori tidak valid"))?
                );
                copy_fields(&mut r, &form, &["uraian", "uraian_belanja", "tags"]);
                r["anggaran"] = json!(parse_money(form.text("anggaran"))?.to_string());
                db::save_audited(&s.pool, "rincian_anggaran", &r, u, "rincian_anggaran", h).await?;
                return Ok(if hx(h) {
                    trigger("refreshPagu")
                } else {
                    redirect(&s.config.url(&format!("/pagu/opd/{pd}")))
                });
            }
            "/pagu/seed-fake-data" => return seed_fake(s, u, h).await,
            _ => {}
        }
    }
    let p = path.trim_matches('/').split('/').collect::<Vec<_>>();
    if p.first() == Some(&"lampiran") {
        return attachment_mutation(s, u, h, method, &p, &form).await;
    }
    if p.len() == 3 && p[0] == "dokumen" && method == Method::POST {
        bidang(u)?;
        let id = parse_id(p[1])?;
        let mut doc = db::get(&s.pool, "dokumen_perencanaans", id).await?;
        match p[2] {
            "set-default" => {
                doc["is_default"] = json!(true);
                db::save_audited(&s.pool, "dokumen_perencanaans", &doc, u, "dokumen", h).await?;
            }
            "toggle-status" => {
                doc["status"] = json!(if doc["status"] == "selesai" {
                    "dalam proses"
                } else {
                    "selesai"
                });
                db::save_audited(&s.pool, "dokumen_perencanaans", &doc, u, "dokumen", h).await?;
            }
            "hapus" | "delete" => {
                delete_record(s, "dokumen_perencanaans", id, u, h).await?;
            }
            _ => return Err(Error::missing()),
        }
        return Ok(redirect(&s.config.url("/dokumen")));
    }
    if p.len() == 4 && p[0] == "admin" && p[1] == "users" && method == Method::POST {
        admin(u)?;
        let id = parse_id(p[2])?;
        if id == db::id(u) {
            return Err(Error::bad(
                "Tidak dapat menghapus atau menonaktifkan akun sendiri",
            ));
        }
        match p[3] {
            "hapus" => delete_record(s, "users", id, u, h).await?,
            "toggle-status" => {
                let mut r = db::get(&s.pool, "users", id).await?;
                r["is_active"] = json!(r["is_active"] != true);
                db::save_audited(&s.pool, "users", &r, u, "user", h).await?;
            }
            _ => return Err(Error::missing()),
        };
        return Ok(redirect(&s.config.url("/admin/users")));
    }
    if p.len() == 3 && p[1] == "delete" && method == Method::DELETE {
        let id = parse_id(p[2])?;
        let table_name = match p[0] {
            "kronologi" => "kejadians",
            "arsip" => "surat",
            "agenda" => "agenda",
            "pagu" => "rincian_anggaran",
            _ => return Err(Error::missing()),
        };
        let r = db::get(&s.pool, table_name, id).await?;
        if table_name == "kejadians" {
            document_access(s, u, r["dokumen_id"].as_i64().unwrap_or(0)).await?;
        }
        if table_name == "rincian_anggaran" {
            opd_access(u, &r["id_pd"])?;
        }
        delete_record(s, table_name, id, u, h).await?;
        let mut response = trigger(match p[0] {
            "kronologi" => "refreshTimeline",
            "arsip" => "refreshSurat",
            "agenda" => "refreshAgenda",
            _ => "refreshPagu",
        });
        if p[0] == "agenda" {
            response.headers_mut().insert(
                "HX-Redirect",
                s.config
                    .url(&format!(
                        "/agenda?bulan={}&deleted=1",
                        db::text(&r, "tanggal").get(..7).unwrap_or("")
                    ))
                    .parse()
                    .unwrap(),
            );
        }
        return Ok(response);
    }
    Err(Error::missing())
}
pub fn parse_money(raw: &str) -> Result<rust_decimal::Decimal, Error> {
    use std::str::FromStr;
    let mut s = raw
        .trim()
        .replace("Rp", "")
        .replace("rp", "")
        .replace(' ', "");
    // Indonesian grouping is explicit when a comma is present or every group is three digits.
    if s.contains(',') {
        s = s.replace('.', "").replace(',', ".");
    } else if s.contains('.') && s.split('.').skip(1).all(|g| g.len() == 3) {
        s = s.replace('.', "");
    }
    let n = rust_decimal::Decimal::from_str(&s)
        .map_err(|_| Error::bad("Nominal anggaran tidak valid"))?;
    if n.is_sign_negative() {
        return Err(Error::bad("Anggaran tidak boleh negatif"));
    }
    Ok(n)
}
async fn save_with_attachments(
    s: &AppState,
    table_name: &str,
    r: &Value,
    u: &Value,
    h: &HeaderMap,
    form: &FormData,
    kind: &str,
) -> Result<Value, Error> {
    let mut tx = s.pool.begin().await?;
    let saved = db::save_tx(&mut tx, table_name, r).await?;
    let mut uploaded = Vec::new();
    let result: Result<(), Error> = async {
        if !form.files.is_empty() {
            let folder = crate::drive::folder_for(s, kind, &saved).await?;
            for f in &form.files {
                let remote = crate::drive::upload(s, f, &folder).await?;
                uploaded.push(db::text(&remote, "id").to_owned());
                let attachment = crate::drive::attachment(kind, db::id(&saved), u, f, &remote);
                db::save_tx(
                    &mut tx,
                    if kind == "kejadian" {
                        "lampiran_kejadians"
                    } else {
                        "attachment_surat"
                    },
                    &attachment,
                )
                .await?;
            }
        }
        if kind == "kejadian" {
            let urls = form
                .fields
                .get("link_urls")
                .or_else(|| form.fields.get("link_url"));
            let titles = form
                .fields
                .get("link_juduls")
                .or_else(|| form.fields.get("link_judul"));
            if let Some(urls) = urls {
                for (i, url) in urls.iter().enumerate() {
                    if url.trim().is_empty() {
                        continue;
                    }
                    let mut record = db::defaults("lampiran_kejadians");
                    record["kejadian_id"] = saved["id"].clone();
                    record["tipe_lampiran"] = json!("link_eksternal");
                    record["external_url"] = json!(external_url(url)?);
                    record["judul"] = json!(
                        titles
                            .and_then(|t| t.get(i))
                            .filter(|t| !t.trim().is_empty())
                            .map(|t| t.as_str())
                            .unwrap_or(url)
                    );
                    db::save_tx(&mut tx, "lampiran_kejadians", &record).await?;
                }
            }
        }
        db::audit_tx(
            &mut tx,
            u,
            if db::id(r) > 0 { "UPDATE" } else { "CREATE" },
            kind,
            db::id(&saved),
            &format!("Simpan {kind}"),
            h,
        )
        .await?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        drop(tx);
        for file in uploaded {
            if let Err(e) = crate::drive::delete(s, &file).await {
                tracing::warn!(error=%e,file_id=%file,"Gagal membersihkan upload");
            }
        }
        return Err(error);
    }
    tx.commit().await?;
    Ok(saved)
}
fn external_url(raw: &str) -> Result<String, Error> {
    let raw = raw.trim();
    let value = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let parsed = reqwest::Url::parse(&value).map_err(|_| Error::bad("URL tidak valid"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(Error::bad("URL harus HTTP(S)"));
    }
    Ok(value)
}
async fn attachment_mutation(
    s: &AppState,
    u: &Value,
    h: &HeaderMap,
    method: &Method,
    p: &[&str],
    form: &FormData,
) -> ResponseResult {
    if p.len() < 3 {
        return Err(Error::missing());
    }
    let kind = p[1];
    let id = parse_id(p[2])?;
    let (table_name, parent_table, parent_key) = match kind {
        "kejadian" => ("lampiran_kejadians", "kejadians", "kejadian_id"),
        "surat" => ("attachment_surat", "surat", "surat_id"),
        "agenda" => ("foto", "agenda", "agenda_id"),
        _ => return Err(Error::missing()),
    };
    if method == Method::DELETE && p.len() == 3 {
        let attachment = db::get(&s.pool, table_name, id).await?;
        let parent = db::get(
            &s.pool,
            parent_table,
            attachment[parent_key].as_i64().unwrap_or(0),
        )
        .await?;
        if kind == "kejadian" {
            document_access(s, u, parent["dokumen_id"].as_i64().unwrap_or(0)).await?;
        }
        delete_record(s, table_name, id, u, h).await?;
        return Ok(Html("").into_response());
    }
    if method != Method::POST || p.len() != 4 || p[3] != "upload" {
        return Err(Error::missing());
    }
    let parent = db::get(&s.pool, parent_table, id).await?;
    if kind == "kejadian" {
        document_access(s, u, parent["dokumen_id"].as_i64().unwrap_or(0)).await?;
    }
    if kind == "kejadian" && form.text("tipe") == "link_eksternal" {
        require_fields(form, &["external_url"])?;
        let mut r = db::defaults(table_name);
        r["kejadian_id"] = json!(id);
        r["tipe_lampiran"] = json!("link_eksternal");
        r["external_url"] = json!(external_url(form.text("external_url"))?);
        r["judul"] = json!(if form.text("judul").is_empty() {
            form.text("external_url")
        } else {
            form.text("judul")
        });
        let saved = db::save_audited(&s.pool, table_name, &r, u, "lampiran", h).await?;
        return Ok(Json(json!({"status":"ok","id":saved["id"],"type":"link"})).into_response());
    }
    let file = form
        .files
        .first()
        .ok_or_else(|| Error::bad("Berkas harus dipilih"))?;
    let folder = crate::drive::folder_for(s, kind, &parent).await?;
    let remote = crate::drive::upload(s, file, &folder).await?;
    let mut r = crate::drive::attachment(kind, id, u, file, &remote);
    if kind == "kejadian" && !form.text("judul").is_empty() {
        r["judul"] = json!(form.text("judul"));
    }
    let saved = match db::save_audited(&s.pool, table_name, &r, u, "lampiran", h).await {
        Ok(v) => v,
        Err(e) => {
            let _ = crate::drive::delete(s, db::text(&remote, "id")).await;
            return Err(e.into());
        }
    };
    Ok(Json(json!({"status":"ok","id":saved["id"],"filename":file.filename,"view_link":remote["webViewLink"],"drive_link":remote["webViewLink"]})).into_response())
}
async fn delete_record(
    s: &AppState,
    table_name: &str,
    id: i64,
    u: &Value,
    h: &HeaderMap,
) -> Result<(), Error> {
    let record = db::get(&s.pool, table_name, id).await?;
    let mut tx = s.pool.begin().await?;
    let a = json!({"id":id});
    let mut remote_ids = Vec::new();
    let child = match table_name {
        "dokumen_perencanaans" => Some((
            "lampiran_kejadians",
            "kejadian_id IN (SELECT id FROM kejadians WHERE dokumen_id=($1->>'id')::integer)",
            "g_drive_file_id",
        )),
        "kejadians" => Some((
            "lampiran_kejadians",
            "kejadian_id=($1->>'id')::integer",
            "g_drive_file_id",
        )),
        "surat" => Some((
            "attachment_surat",
            "surat_id=($1->>'id')::integer",
            "drive_file_id",
        )),
        "agenda" => Some(("foto", "agenda_id=($1->>'id')::integer", "drive_file_id")),
        _ => None,
    };
    if let Some((child, filter, key)) = child {
        remote_ids = db::rows(
            &s.pool,
            &format!("SELECT {key} AS file_id FROM {child} WHERE {filter}"),
            a.clone(),
        )
        .await?
        .iter()
        .map(|r| db::text(r, "file_id").to_owned())
        .collect();
        db::tx_exec(
            &mut tx,
            &format!("DELETE FROM {child} WHERE {filter}"),
            a.clone(),
        )
        .await?;
    }
    if table_name == "dokumen_perencanaans" {
        db::tx_exec(
            &mut tx,
            "DELETE FROM kejadians WHERE dokumen_id=($1->>'id')::integer",
            a.clone(),
        )
        .await?;
    }
    if table_name == "surat" {
        db::tx_exec(
            &mut tx,
            "UPDATE agenda SET surat_id=NULL WHERE surat_id=($1->>'id')::integer",
            a.clone(),
        )
        .await?;
    }
    if table_name == "users" {
        for (table, key) in [
            ("dokumen_perencanaans", "created_by_id"),
            ("kejadians", "created_by_id"),
            ("surat", "created_by_id"),
            ("agenda", "created_by_id"),
            ("foto", "uploaded_by_id"),
            ("attachment_surat", "uploaded_by_id"),
        ] {
            db::tx_exec(
                &mut tx,
                &format!("UPDATE {table} SET {key}=NULL WHERE {key}=($1->>'id')::integer"),
                a.clone(),
            )
            .await?;
        }
    }
    for key in ["g_drive_file_id", "drive_file_id"] {
        if let Some(v) = record[key].as_str().filter(|v| !v.is_empty()) {
            remote_ids.push(v.to_owned());
        }
    }
    assert!(db::defaults(table_name).is_object());
    db::tx_exec(
        &mut tx,
        &format!("DELETE FROM {table_name} WHERE id=($1->>'id')::integer"),
        a,
    )
    .await?;
    db::audit_tx(
        &mut tx,
        u,
        "DELETE",
        table_name,
        id,
        &format!("Hapus {table_name} #{id}"),
        h,
    )
    .await?;
    tx.commit().await?;
    for remote in remote_ids.into_iter().filter(|v| !v.is_empty()) {
        if let Err(e) = crate::drive::delete(s, &remote).await {
            tracing::warn!(error=%e,file_id=%remote,"Berkas Drive belum terhapus");
        }
    }
    Ok(())
}
async fn seed_fake(s: &AppState, u: &Value, h: &HeaderMap) -> ResponseResult {
    // Demo rows require an explicit flag and administrator; never clear existing rows.
    admin(u)?;
    if std::env::var("ENABLE_DEMO_SEED").as_deref() != Ok("true") {
        return Err(Error::bad(
            "Aktifkan ENABLE_DEMO_SEED=true hanya pada database uji",
        ));
    }
    let opds = table(s, "SELECT * FROM ta_opd WHERE is_pd=1 AND aktif=1").await?;
    let cats = table(s, "SELECT * FROM kategori_belanja").await?;
    if opds.is_empty() || cats.is_empty() {
        return Err(Error::bad("Master OPD dan kategori belanja harus tersedia"));
    }
    let mut tx = s.pool.begin().await?;
    for i in 0..150 {
        let mut r = db::defaults("rincian_anggaran");
        r["id_pd"] = opds[i % opds.len()]["id_sub_pd"].clone();
        r["id_kategori"] = cats[i % cats.len()]["id"].clone();
        r["uraian"] = json!(format!("Contoh rincian anggaran {}", i + 1));
        r["uraian_belanja"] = json!("Data demonstrasi");
        r["anggaran"] = json!((i + 15) * 1_000_000);
        r["tags"] = json!("#DEMO");
        db::save_tx(&mut tx, "rincian_anggaran", &r).await?;
    }
    db::audit_tx(
        &mut tx,
        u,
        "CREATE",
        "rincian_anggaran",
        0,
        "Buat 150 data demonstrasi",
        h,
    )
    .await?;
    tx.commit().await?;
    Ok(redirect(&s.config.url("/pagu")))
}
