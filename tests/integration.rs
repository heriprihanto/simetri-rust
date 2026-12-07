use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use simetri_rust::{AppState, auth, config::Config, db, sqlx};
use std::process::{Child, Command, Stdio};
use tower::ServiceExt;

struct Postgres {
    child: Child,
    _dir: tempfile::TempDir,
}
impl Drop for Postgres {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Postgres {
    async fn start() -> (Self, sqlx::PgPool) {
        let dir = tempfile::Builder::new()
            .prefix("simetri-pg-")
            .tempdir_in("/tmp")
            .unwrap();
        let data = dir.path().join("data");
        let output = Command::new("initdb")
            .args([
                "-D",
                data.to_str().unwrap(),
                "-A",
                "trust",
                "--no-locale",
                "-E",
                "UTF8",
            ])
            .output()
            .expect("Install PostgreSQL (initdb/postgres) to run the integration test");
        assert!(
            output.status.success(),
            "initdb: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = std::fs::File::create(dir.path().join("postgres.log")).unwrap();
        let child = Command::new("postgres")
            .args([
                "-D",
                data.to_str().unwrap(),
                "-k",
                dir.path().to_str().unwrap(),
                "-h",
                "",
                "-c",
                "fsync=off",
                "-c",
                "synchronous_commit=off",
            ])
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        let pg = Self { child, _dir: dir };
        let options = sqlx::postgres::PgConnectOptions::new()
            .socket(pg._dir.path())
            .database("postgres");
        let mut pool = None;
        for _ in 0..100 {
            match sqlx::postgres::PgPoolOptions::new()
                .max_connections(10)
                .connect_with(options.clone())
                .await
            {
                Ok(p) => {
                    pool = Some(p);
                    break;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
            }
        }
        let pool = pool.unwrap_or_else(|| {
            panic!(
                "postgres: {}",
                std::fs::read_to_string(pg._dir.path().join("postgres.log")).unwrap()
            )
        });
        (pg, pool)
    }
}
async fn request(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
    hx: bool,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        req = req.header(header::COOKIE, format!("simetri_session={token}"));
    }
    if hx {
        req = req.header("HX-Request", "true");
    }
    if method == "POST" {
        req = req.header(
            header::CONTENT_TYPE,
            if path.contains("/api/") {
                "application/json"
            } else {
                "application/x-www-form-urlencoded"
            },
        );
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(body.to_vec()).unwrap())
}
async fn save(pool: &sqlx::PgPool, table: &str, fields: Value) -> Value {
    let mut r = db::defaults(table);
    for (k, v) in fields.as_object().unwrap() {
        r[k] = v.clone();
    }
    db::save(pool, table, &r).await.unwrap()
}
fn form(fields: &[(&str, &str)]) -> String {
    serde_urlencoded::to_string(fields).unwrap()
}
fn token(c: &Config, u: &Value) -> String {
    auth::token(
        &c.secret,
        &db::id(u).to_string(),
        db::text(u, "email"),
        3600,
    )
    .unwrap()
}

#[tokio::test]
async fn end_to_end_native_rust_with_isolated_postgres() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    // All data, sockets, and logs are private to this fixture. No .env or production DB.
    let (_pg, pool) = Postgres::start().await;
    sqlx::raw_sql(include_str!("../migrations/001_schema.sql"))
        .execute(&pool)
        .await
        .unwrap();
    db::seed(&pool, "admin@test.local").await.unwrap();
    db::seed(&pool, "admin@test.local").await.unwrap();
    assert_eq!(
        db::rows(&pool, "SELECT * FROM master_jenis_kejadians", json!({}))
            .await
            .unwrap()
            .len(),
        21
    );
    sqlx::raw_sql("INSERT INTO ta_opd (id_sub_pd,id_pd,kode,nama_pd,nip_kepala,nama_kepala,is_pd,bidangurusan,nama_pd_singkat,jabatan_kepala,alamat,telp,email,aktif) VALUES (1,1,'01','Dinas Satu','','',1,'','Satu','','','','',1),(2,2,'02','Dinas Dua','','',1,'','Dua','','','','',1);").execute(&pool).await.unwrap();
    let admin = db::one(&pool, "SELECT * FROM users WHERE role='admin'", json!({}))
        .await
        .unwrap();
    let bidang=save(&pool,"users",json!({"email":"bidang@test.local","role":"user_bidang","no_hp":"081234567890","name":"Staf Bidang"})).await;
    let opd = save(
        &pool,
        "users",
        json!({"email":"opd@test.local","role":"user_opd","opd_id":1}),
    )
    .await;
    let no_opd = save(
        &pool,
        "users",
        json!({"email":"no-opd@test.local","role":"user_opd","opd_id":null}),
    )
    .await;
    let city=save(&pool,"dokumen_perencanaans",json!({"nama":"RKPD Kota 2027","alias":"rkpd","jenis":"RKPD","tahun_awal":2027,"tahun_akhir":2027,"is_default":true})).await;
    let own = save(
        &pool,
        "dokumen_perencanaans",
        json!({"nama":"Renja Dinas Satu","alias":"renja","jenis":"Renja","opd_id":1}),
    )
    .await;
    let other = save(
        &pool,
        "dokumen_perencanaans",
        json!({"nama":"Renja Dinas Dua","jenis":"Renja","opd_id":2}),
    )
    .await;
    let k=save(&pool,"kejadians",json!({"dokumen_id":city["id"],"tanggal_kejadian":"2026-12-04T09:00:00","judul_kejadian":"Rapat RKPD kota","jenis_kejadian":"Musrenbang","uraian_kronologi":"Pembahasan RKPD"})).await;
    let own_k=save(&pool,"kejadians",json!({"dokumen_id":own["id"],"tanggal_kejadian":"2026-12-04T09:00:00","judul_kejadian":"Rapat Renja satu","jenis_kejadian":"Musrenbang"})).await;
    save(&pool,"kejadians",json!({"dokumen_id":other["id"],"tanggal_kejadian":"2026-12-04T09:00:00","judul_kejadian":"Rahasia OPD dua","jenis_kejadian":"Musrenbang"})).await;
    let surat=save(&pool,"surat",json!({"jenis_surat":"Surat Masuk","nomor_surat":"001/RKPD","tanggal_surat":"2026-12-04","pihak":"Bappeda","perihal":"Undangan Rapat RKPD"})).await;
    let agenda=save(&pool,"agenda",json!({"judul":"Rapat RKPD","tanggal":"2026-12-04","kategori":"Rapat","jam_mulai":"09:00","surat_id":surat["id"]})).await;
    let category = save(
        &pool,
        "kategori_belanja",
        json!({"jenis":"BELANJA PEGAWAI","kategori":"Gaji ASN","nomor":1}),
    )
    .await;
    let budget = save(
        &pool,
        "rincian_anggaran",
        json!({"id_pd":1,"id_kategori":category["id"],"uraian":"Gaji ASN","anggaran":"1234567.89"}),
    )
    .await;
    let mut config = Config::development();
    config.validate().unwrap();
    let a = token(&config, &admin);
    let b = token(&config, &bidang);
    let o = token(&config, &opd);
    let n = token(&config, &no_opd);
    let state = AppState::new(config.clone(), pool.clone()).unwrap();
    let app = simetri_rust::router(state.clone());
    for path in ["/healthz", "/readyz", "/login"] {
        let (status, _, body) = request(&app, "GET", path, None, "", false).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
    for path in [
        "/kronologi",
        "/dokumen",
        "/arsip",
        "/agenda?bulan=2026-12",
        "/admin/users",
        "/admin/audit",
        "/admin/whatsapp",
        "/pagu",
        "/pagu/opd/1",
        "/chatbot",
        "/kronologi/form",
        "/arsip/form",
        "/agenda/form",
        "/pagu/form",
    ] {
        let (status, _, body) = request(&app, "GET", path, Some(&a), "", false).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert!(!body.is_empty());
    }
    // Native mode closes the legacy webhook, including forged authorized senders.
    for method in ["GET", "POST"] {
        assert_eq!(
            request(&app, method, "/api/whatsapp", None, "{}", false)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    for path in [
        "/admin/whatsapp",
        "/admin/whatsapp/status",
        "/admin/whatsapp/qr",
    ] {
        assert_eq!(
            request(&app, "GET", path, Some(&b), "", false).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(&app, "GET", path, None, "", false).await.0,
            StatusCode::SEE_OTHER
        );
    }
    let (status, headers, body) =
        request(&app, "GET", "/admin/whatsapp/status", Some(&a), "", false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    let snapshot: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(snapshot["mode"], "native");
    assert_eq!(snapshot["phase"], "stopped");
    assert_eq!(snapshot["qr_available"], false);
    assert_eq!(
        request(&app, "GET", "/admin/whatsapp/qr", Some(&a), "", false)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    for action in ["start", "stop", "logout"] {
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/admin/whatsapp/{action}"),
                Some(&a),
                "action_token=forged",
                false
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &app,
            "POST",
            "/admin/whatsapp/stop",
            Some(&a),
            &format!("action_token={}", state.whatsapp.action_token),
            false
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    for path in [
        format!("/kronologi/form/{}", k["id"]),
        format!("/kronologi/detail/{}", k["id"]),
        format!("/arsip/form/{}", surat["id"]),
        format!("/agenda/form/{}", agenda["id"]),
        format!("/pagu/form/{}", budget["id"]),
    ] {
        let (status, _, body) = request(&app, "GET", &path, Some(&a), "", true).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
    let (_, headers, _) = request(&app, "GET", "/kronologi", None, "", true).await;
    assert_eq!(headers["HX-Redirect"], "/login");
    assert_eq!(
        request(&app, "GET", "/admin/users", Some(&b), "", false)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &app,
            "GET",
            &format!("/kronologi/detail/{}", k["id"]),
            Some(&o),
            "",
            false
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &app,
            "GET",
            &format!("/kronologi/detail/{}", own_k["id"]),
            Some(&o),
            "",
            false
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, _, body) = request(&app, "GET", "/kronologi?dokumen_id=", Some(&n), "", true).await;
    assert!(!body.contains("Rapat RKPD kota"));
    assert!(!body.contains("Rapat Renja satu"));
    let (_, _, body) = request(&app, "GET", "/kronologi?dokumen_id=", Some(&o), "", true).await;
    assert!(body.contains("Rapat Renja satu"));
    assert!(!body.contains("Rahasia OPD dua"));
    assert_eq!(
        request(&app, "POST", "/dokumen/simpan", Some(&o), "", false)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let body = form(&[
        ("nama", "RKPD Baru"),
        ("jenis", "RKPD"),
        ("alias", "baru"),
        ("tahun_awal", "2028"),
        ("tahun_akhir", "2028"),
        ("is_active", "true"),
        ("is_default", "true"),
    ]);
    assert_eq!(
        request(&app, "POST", "/dokumen/simpan", Some(&b), &body, false)
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        db::rows(
            &pool,
            "SELECT id FROM dokumen_perencanaans WHERE is_default=true",
            json!({})
        )
        .await
        .unwrap()
        .len(),
        1
    );
    let body = form(&[
        ("jenis_surat", "Surat Keluar"),
        ("nomor_surat", "002/ABC"),
        ("tanggal_surat", "2026-12-04"),
        ("pihak", "Dinas"),
        ("perihal", "Surat baru"),
    ]);
    let (status, h, body) = request(&app, "POST", "/arsip/save", Some(&b), &body, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(h["HX-Trigger"], "refreshSurat");
    let body = form(&[
        ("judul", "Agenda Baru"),
        ("kategori", "Rapat"),
        ("tanggal", "2026-12-05"),
    ]);
    let (status, h, body) = request(&app, "POST", "/agenda/save", Some(&b), &body, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(h["HX-Redirect"].to_str().unwrap().contains("2026-12"));
    let doc = city["id"].to_string();
    let body = form(&[
        ("dokumen_id", &doc),
        ("judul_kejadian", "Kejadian baru"),
        ("jenis_kejadian", "Musrenbang"),
        ("waktu_kejadian", "2026-12-04T10:00"),
        ("link_urls", "https://example.test/dokumen"),
        ("link_juduls", "Dokumen rujukan"),
    ]);
    let (status, _, body) = request(&app, "POST", "/kronologi/save", Some(&b), &body, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        db::rows(
            &pool,
            "SELECT * FROM lampiran_kejadians WHERE external_url='https://example.test/dokumen'",
            json!({})
        )
        .await
        .unwrap()
        .len(),
        1
    );
    let body = form(&[
        ("id_pd", "2"),
        ("id_kategori", "1"),
        ("uraian", "Belanja OPD"),
        ("anggaran", "Rp 2.500.000,25"),
    ]);
    let (status, _, reply) = request(&app, "POST", "/pagu/save", Some(&o), &body, true).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let r = db::one(
        &pool,
        "SELECT id_pd,anggaran FROM rincian_anggaran WHERE uraian='Belanja OPD'",
        json!({}),
    )
    .await
    .unwrap();
    assert_eq!(r["id_pd"], 1);
    assert_eq!(r["anggaran"].to_string(), "2500000.25");
    assert_eq!(
        request(&app, "POST", "/pagu/save", Some(&n), &body, true)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, _, reply) = request(
        &app,
        "POST",
        "/api/chatbot",
        Some(&o),
        r#"{"message":"Rapat"}"#,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(!reply.contains("Rahasia OPD dua"));
    assert!(reply.contains("Renja satu"));
    let searched = simetri_rust::messaging::search_reply(
        &state,
        &db::decorate(opd.clone()),
        "simetri-cari Rapat",
    )
    .await
    .unwrap();
    assert!(!searched.to_string().contains("Rahasia OPD dua"));
    assert_eq!(searched["kejadian_count"], 1);
    let user_body = form(&[
        ("email", "new@test.local"),
        ("role", "user_bidang"),
        ("is_active", "true"),
        ("name", "Baru"),
    ]);
    assert_eq!(
        request(
            &app,
            "POST",
            "/admin/users/simpan",
            Some(&a),
            &user_body,
            false
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/admin/users/simpan",
            Some(&a),
            &user_body,
            false
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let new_user = db::one(
        &pool,
        "SELECT * FROM users WHERE email='new@test.local'",
        json!({}),
    )
    .await
    .unwrap();
    let new_token = token(&config, &new_user);
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("/admin/users/{}/toggle-status", new_user["id"]),
            Some(&a),
            "",
            false
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        request(&app, "GET", "/arsip", Some(&new_token), "", false)
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("/admin/users/{}/hapus", admin["id"]),
            Some(&a),
            "",
            false
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &app,
            "GET",
            "/oauthcallback?state=forged&code=bad",
            None,
            "",
            false
        )
        .await
        .1[header::LOCATION],
        "/login?error=invalid_state"
    );
    assert_eq!(
        request(
            &app,
            "DELETE",
            &format!("/arsip/delete/{}", surat["id"]),
            Some(&a),
            "",
            true
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(db::get(&pool, "agenda", db::id(&agenda)).await.unwrap()["surat_id"].is_null());
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("/dokumen/{}/hapus", city["id"]),
            Some(&a),
            "",
            false
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    assert!(
        db::rows(
            &pool,
            "SELECT * FROM kejadians WHERE dokumen_id=($1->>'id')::integer",
            json!({"id":city["id"]})
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        db::rows(&pool, "SELECT * FROM audit_logs", json!({}))
            .await
            .unwrap()
            .len()
            >= 8
    );
    let mut prefixed = config.clone();
    prefixed.root_path = "/simetri".into();
    let prefixed = simetri_rust::router(AppState::new(prefixed, pool.clone()).unwrap());
    for prefix in ["", "/simetri"] {
        for page in ["/login", "/arsip", "/static/css/app.css"] {
            let path = format!("{prefix}{page}");
            let (status, _, body) = request(&prefixed, "GET", &path, Some(&a), "", false).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
        }
    }
    let (_, _, body) = request(&prefixed, "GET", "/simetri/login", None, "", false).await;
    assert!(
        body.replace("&#x2f;", "/").contains("/simetri/auth/google"),
        "{body}"
    );
    pool.close().await;
}

#[derive(Clone, Default)]
struct MockLog {
    requests: std::sync::Arc<tokio::sync::Mutex<Vec<(String, Value)>>>,
}
async fn mock_service(
    axum::extract::State(log): axum::extract::State<MockLog>,
    req: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = req.uri().path().to_owned();
    let method = req.method().to_owned();
    let headers = req.headers().clone();
    let body = req.into_body().collect().await.unwrap().to_bytes();
    let content = serde_json::from_slice::<Value>(&body)
        .unwrap_or_else(|_| json!(String::from_utf8_lossy(&body).to_string()));
    log.requests
        .lock()
        .await
        .push((format!("{method} {path}"), content));
    match (method.as_str(),path.as_str()){
        ("POST","/send/message")=>{assert_eq!(headers["X-Device-Id"],"Simetri");axum::Json(json!({"status":"ok"})).into_response()},
        ("POST","/token")=>axum::Json(json!({"access_token":"mock-token","expires_in":3600})).into_response(),
        ("GET","/userinfo")=>axum::Json(json!({"email":"admin@test.local","verified_email":true,"name":"Admin Google","picture":"https://example.test/avatar.png"})).into_response(),
        ("GET","/drive/files")=>axum::Json(json!({"files":[{"id":"folder-1"}]})).into_response(),
        ("POST","/drive/upload")=>{assert!(headers["content-type"].to_str().unwrap().starts_with("multipart/related"));assert_eq!(headers["authorization"],"Bearer mock-token");axum::Json(json!({"id":"remote-file-1","webViewLink":"https://drive.google.com/file/d/remote-file-1/view","webContentLink":"https://drive.google.com/uc?id=remote-file-1"})).into_response()},
        ("POST","/models/gemini-3.5-flash:generateContent")=>{assert_eq!(headers["x-goog-api-key"],"mock-gemini");axum::Json(json!({"candidates":[{"content":{"parts":[{"text":"Jawaban dari konteks RKPD."}]}}]})).into_response()},
        ("GET","/media/test.pdf")=>([("content-type","application/pdf")],"%PDF-1.4 mock document").into_response(),
        _ if path.ends_with("/download")=>axum::Json(json!({"results":{"file_path":"media/test.pdf","filename":"test.pdf"}})).into_response(),
        _ if path.starts_with("/drive/files/")=>StatusCode::NO_CONTENT.into_response(),
        _=>StatusCode::NOT_FOUND.into_response()
    }
}
async fn wa_request(app: &Router, payload: Value, auth: Option<&str>) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/whatsapp")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(auth) = auth {
        req = req.header(header::AUTHORIZATION, auth);
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::from(payload.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}
fn wa(id: &str, text: &str) -> Value {
    json!({"event":"message","device_id":"Simetri","payload":{"id":id,"from":"6281234567890@s.whatsapp.net","body":text,"is_from_me":false}})
}
async fn multipart(
    app: &Router,
    path: &str,
    token: &str,
    fields: &[(&str, &str)],
) -> (StatusCode, Value) {
    let boundary = "simetri-test-boundary";
    let mut body = String::new();
    for (k, v) in fields {
        body.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
        ));
    }
    body.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"test.pdf\"\r\nContent-Type: application/pdf\r\n\r\n%PDF-1.4 mock document\r\n--{boundary}--\r\n"));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::COOKIE, format!("simetri_session={token}"))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"raw":String::from_utf8_lossy(&bytes)})),
    )
}

#[tokio::test]
async fn google_drive_gemini_whatsapp_work_against_local_mocks() {
    use simetri_rust::ServiceEndpoints;
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let (_pg, pool) = Postgres::start().await;
    sqlx::raw_sql(include_str!("../migrations/001_schema.sql"))
        .execute(&pool)
        .await
        .unwrap();
    db::seed(&pool, "admin@test.local").await.unwrap();
    let user=save(&pool,"users",json!({"email":"staff@test.local","name":"Staf","role":"user_bidang","no_hp":"081234567890"})).await;
    let inactive = save(
        &pool,
        "users",
        json!({"email":"inactive@test.local","no_hp":"089999999999","is_active":false}),
    )
    .await;
    let _ = inactive;
    let doc=save(&pool,"dokumen_perencanaans",json!({"nama":"RKPD 2027","alias":"rkpd","jenis":"RKPD","tahun_awal":2027,"tahun_akhir":2027})).await;
    save(
        &pool,
        "agenda",
        json!({"judul":"Rapat RKPD","tanggal":"2026-12-04","kategori":"Rapat","jam_mulai":"09:00"}),
    )
    .await;
    save(&pool,"surat",json!({"jenis_surat":"Surat Masuk","nomor_surat":"001/RKPD","tanggal_surat":"2026-12-04","pihak":"Bappeda","perihal":"Undangan RKPD"})).await;
    let log = MockLog::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mock = Router::new().fallback(mock_service).with_state(log.clone());
    let mock_task = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let mut config = Config::development();
    config.google_id = "mock-client".into();
    config.google_secret = "mock-secret".into();
    config.wa_url = format!("{base}/send/message");
    config.wa_mode = "gateway".into();
    config.gemini_key = "mock-gemini".into();
    // Never read a developer's real service account in the failed-upload case.
    config.service_account = _pg
        ._dir
        .path()
        .join("missing-service-account.json")
        .to_string_lossy()
        .into_owned();
    config.validate().unwrap();
    let endpoints = ServiceEndpoints {
        oauth_authorize: format!("{base}/authorize"),
        oauth_token: format!("{base}/token"),
        oauth_userinfo: format!("{base}/userinfo"),
        drive_files: format!("{base}/drive/files"),
        drive_upload: format!("{base}/drive/upload"),
        gemini_models: format!("{base}/models"),
    };
    let state = AppState::with_services(config.clone(), pool.clone(), endpoints.clone()).unwrap();
    *state.drive_token.lock().await =
        Some(("mock-token".into(), chrono::Utc::now().timestamp() + 3600));
    let app = simetri_rust::router(state.clone());
    let t = token(&config, &user);
    // OAuth state cookie and single-use deletion, then actual HTTP token/userinfo requests.
    let (status, headers, _) = request(&app, "GET", "/auth/google", None, "", false).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let auth_url = reqwest::Url::parse(headers[header::LOCATION].to_str().unwrap()).unwrap();
    let state_nonce = auth_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/oauthcallback?code=mock-code&state={state_nonce}"))
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/kronologi");
    let cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .collect::<Vec<_>>();
    assert!(cookies.iter().any(|c| c.starts_with("simetri_session=")));
    assert!(
        cookies
            .iter()
            .any(|c| c.contains("simetri_oauth_state=;") && c.contains("Max-Age=0"))
    );
    assert_eq!(
        db::one(
            &pool,
            "SELECT name FROM users WHERE email='admin@test.local'",
            json!({})
        )
        .await
        .unwrap()["name"],
        "Admin Google"
    );
    let (status, _, reply) = request(
        &app,
        "POST",
        "/api/chatbot",
        Some(&t),
        r#"{"message":"RKPD"}"#,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(reply.contains("Jawaban dari konteks RKPD"));
    let fields = [
        ("jenis_surat", "Surat Masuk"),
        ("nomor_surat", "002/UPLOAD"),
        ("tanggal_surat", "2026-12-04"),
        ("pihak", "Bappeda"),
        ("perihal", "Lampiran baru"),
    ];
    let (status, result) = multipart(&app, "/arsip/save", &t, &fields).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(
        db::one(
            &pool,
            "SELECT count(*) AS n FROM attachment_surat",
            json!({})
        )
        .await
        .unwrap()["n"],
        1
    );
    let (status, result) = wa_request(&app, wa("search-1", "simetri-cari RKPD"), None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["search"]["status"], "success");
    assert_eq!(result["auto_reply"]["sent"], true);
    let (_, result) = wa_request(&app, wa("search-1", "simetri-cari RKPD"), None).await;
    assert_eq!(result["status"], "ignored");
    let (_, result) = wa_request(
        &app,
        wa("agenda-1", "simetri-agenda tanggal 2026-12-04"),
        None,
    )
    .await;
    assert_eq!(result["agenda"]["count"], 1);
    let mut group = wa("group-1", "simetri-cari RKPD");
    group["payload"]["chat_id"] = json!("123@g.us");
    let (_, result) = wa_request(&app, group, None).await;
    assert_eq!(result["status"], "ignored");
    let mut unauthorized = wa("bad-1", "simetri-agenda hari ini");
    unauthorized["payload"]["from"] = json!("6289999999999@s.whatsapp.net");
    let (_, result) = wa_request(&app, unauthorized, None).await;
    assert_eq!(result["agenda"]["status"], "unauthorized");
    let mut search_media = wa("priority-1", "simetri-cari RKPD");
    search_media["payload"]["media_url"] = json!("http://unreachable.invalid/test.pdf");
    let (status, result) = wa_request(&app, search_media, None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, result) = wa_request(
        &app,
        wa("chron-1", "simetri rkpd Rapat koordinasi RKPD bersama OPD"),
        None,
    )
    .await;
    assert_eq!(result["kejadian"]["status"], "success", "{result}");
    let kejadian = result["kejadian"]["kejadian_id"].as_i64().unwrap();
    assert_eq!(result["kejadian"]["dokumen_id"], doc["id"]);
    let mut media = wa("chron-media-1", "");
    media["payload"]["document"] =
        json!({"url":format!("{base}/media/test.pdf"),"filename":"test.pdf"});
    let (status, result) = wa_request(&app, media, None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(
        db::one(
            &pool,
            "SELECT count(*) AS n FROM lampiran_kejadians WHERE kejadian_id=($1->>'id')::integer",
            json!({"id":kejadian})
        )
        .await
        .unwrap()["n"],
        1
    );
    // A new runtime starts a fresh archive session, including pending caption + media.
    let state2 = AppState::with_services(config.clone(), pool.clone(), endpoints.clone()).unwrap();
    *state2.drive_token.lock().await =
        Some(("mock-token".into(), chrono::Utc::now().timestamp() + 3600));
    let app2 = simetri_rust::router(state2);
    let (_, result) = wa_request(
        &app2,
        wa(
            "archive-pending",
            "arsipkan Surat Masuk perihal: Undangan baru",
        ),
        None,
    )
    .await;
    assert_eq!(result["archive"]["status"], "pending_media");
    let mut media = wa("archive-media", "");
    media["payload"]["document"] =
        json!({"url":format!("{base}/media/test.pdf"),"filename":"test.pdf"});
    let (status, result) = wa_request(&app2, media, None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let archived = result["archive"]["surat_id"].as_i64().unwrap();
    let (_, result) = wa_request(
        &app2,
        wa("archive-correction", "ubah perihal: Koreksi Undangan"),
        None,
    )
    .await;
    assert_eq!(result["archive"]["status"], "success");
    assert_eq!(
        db::get(&pool, "surat", archived).await.unwrap()["perihal"],
        "Koreksi Undangan"
    );
    // File first, then caption, followed by quoted-file download.
    let state3 = AppState::with_services(config.clone(), pool.clone(), endpoints.clone()).unwrap();
    *state3.drive_token.lock().await =
        Some(("mock-token".into(), chrono::Utc::now().timestamp() + 3600));
    let app3 = simetri_rust::router(state3);
    let mut media = wa("cache-media", "");
    media["payload"]["media_url"] = json!(format!("{base}/media/test.pdf"));
    let (_, result) = wa_request(&app3, media, None).await;
    assert_eq!(result["archive"]["status"], "pending_command");
    let (_, result) = wa_request(
        &app3,
        wa(
            "cache-caption",
            "arsipkan Surat Keluar perihal: Berkas dari cache",
        ),
        None,
    )
    .await;
    assert_eq!(result["archive"]["status"], "success");
    let mut quoted = wa("quoted", "arsipkan Surat Masuk perihal: Berkas kutipan");
    quoted["payload"]["replied_to_id"] = json!("quoted-source");
    let (status, result) = wa_request(&app3, quoted, None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["archive"]["status"], "success");
    // Quoted cached media is used without contacting the download endpoint.
    let state4 = AppState::with_services(config.clone(), pool.clone(), endpoints.clone()).unwrap();
    *state4.drive_token.lock().await =
        Some(("mock-token".into(), chrono::Utc::now().timestamp() + 3600));
    let app4 = simetri_rust::router(state4);
    let mut media = wa("cached-quote-file", "");
    media["payload"]["media_url"] = json!(format!("{base}/media/test.pdf"));
    let (_, result) = wa_request(&app4, media, None).await;
    assert_eq!(result["archive"]["status"], "pending_command");
    let mut quoted = wa(
        "cached-quote-command",
        "arsipkan Surat Masuk perihal: Kutipan cache",
    );
    quoted["payload"]["replied_to_id"] = json!("cached-quote-file");
    let (status, result) = wa_request(&app4, quoted, None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["archive"]["attachments"], 1);
    assert!(
        !log.requests
            .lock()
            .await
            .iter()
            .any(|(path, _)| path == "GET /message/cached-quote-file/download")
    );
    let state5 = AppState::with_services(config.clone(), pool.clone(), endpoints.clone()).unwrap();
    *state5.drive_token.lock().await =
        Some(("mock-token".into(), chrono::Utc::now().timestamp() + 3600));
    let app5 = simetri_rust::router(state5);
    let mut forwarded = wa("forwarded-file", "");
    forwarded["payload"]["context_info"] = json!({"is_forwarded":true});
    forwarded["payload"]["document"] =
        json!({"url":format!("{base}/media/test.pdf"),"filename":"test.pdf"});
    let (status, result) = wa_request(&app5, forwarded, None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let forwarded_id = result["archive"]["surat_id"].as_i64().unwrap();
    let (status, result) = wa_request(
        &app5,
        wa(
            "forwarded-caption",
            "simetri rkpd Rapat kronologi dari berkas terusan",
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let migrated = result["kejadian"]["kejadian_id"].as_i64().unwrap();
    assert!(db::get(&pool, "surat", forwarded_id).await.is_err());
    assert_eq!(
        db::one(
            &pool,
            "SELECT count(*) AS n FROM lampiran_kejadians WHERE kejadian_id=($1->>'id')::integer",
            json!({"id":migrated})
        )
        .await
        .unwrap()["n"],
        1
    );
    // Webhook status contains no database content or generated reply.
    let payload = wa("concurrent-duplicate", "simetri-cari RKPD");
    let (first, second) = tokio::join!(
        wa_request(&app, payload.clone(), None),
        wa_request(&app, payload, None)
    );
    assert!(first.1["status"] == "ignored" || second.1["status"] == "ignored");
    assert!(first.1.get("reply").is_none() && first.1["search"].get("reply").is_none());
    assert!(second.1.get("reply").is_none() && second.1["search"].get("reply").is_none());
    // Failed upload rolls back record creation; no blank attachment is inserted.
    let no_drive =
        AppState::with_services(config.clone(), pool.clone(), endpoints.clone()).unwrap();
    let app_no_drive = simetri_rust::router(no_drive);
    let before = db::one(&pool, "SELECT count(*) AS n FROM surat", json!({}))
        .await
        .unwrap()["n"]
        .clone();
    let (status, _) = multipart(&app_no_drive, "/arsip/save", &t, &fields).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        db::one(&pool, "SELECT count(*) AS n FROM surat", json!({}))
            .await
            .unwrap()["n"],
        before
    );
    let mut secured_config = config;
    secured_config.wa_user = "gateway".into();
    secured_config.wa_password = "secret".into();
    let secured = simetri_rust::router(
        AppState::with_services(secured_config, pool.clone(), endpoints).unwrap(),
    );
    assert_eq!(
        wa_request(&secured, wa("secure-1", "simetri-cari RKPD"), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, result) = wa_request(
        &secured,
        wa("secure-2", "simetri-cari RKPD"),
        Some("Basic Z2F0ZXdheTpzZWNyZXQ="),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let log = log.requests.lock().await;
    assert!(log.iter().any(|(path, _)| path == "POST /drive/upload"));
    assert!(
        log.iter()
            .any(|(path, _)| path == "GET /message/quoted-source/download")
    );
    assert!(log.iter().any(|(path, _)| path == "POST /send/message"));
    mock_task.abort();
    pool.close().await;
}
