use crate::sqlx::{self, PgPool, Postgres, Transaction};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::sync::OnceLock;

pub fn now() -> chrono::NaiveDateTime {
    (chrono::Utc::now() + chrono::Duration::hours(7)).naive_utc()
}
pub fn defaults(table: &str) -> Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    let mut record = DATA
        .get_or_init(|| serde_json::from_str(include_str!("defaults.json")).unwrap())[table]
        .clone();
    if let Some(map) = record.as_object_mut() {
        for v in map.values_mut() {
            if *v == "__NOW__" {
                *v = json!(now().format("%Y-%m-%dT%H:%M:%S").to_string());
            }
        }
    }
    record
}
pub fn constants(key: &str) -> Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| serde_json::from_str(include_str!("constants.json")).unwrap())[key].clone()
}
pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
pub fn id(v: &Value) -> i64 {
    v["id"].as_i64().unwrap_or(0)
}
pub async fn rows(pool: &PgPool, sql: &str, args: Value) -> Result<Vec<Value>> {
    let statement = format!("SELECT to_jsonb(r) FROM ({sql}) r");
    let query = sqlx::query_scalar::<_, Value>(&statement);
    Ok(if sql.contains("$1") {
        query.bind(sqlx::types::Json(args)).fetch_all(pool).await?
    } else {
        query.fetch_all(pool).await?
    })
}
pub async fn one(pool: &PgPool, sql: &str, args: Value) -> Result<Value> {
    rows(pool, sql, args)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("Tidak ditemukan"))
}
pub async fn get(pool: &PgPool, table: &str, id: i64) -> Result<Value> {
    assert!(defaults(table).is_object());
    one(
        pool,
        &format!(
            "SELECT * FROM {table} WHERE {}=($1->>'id')::integer",
            if table == "ta_opd" { "id_sub_pd" } else { "id" }
        ),
        json!({"id":id}),
    )
    .await
}
pub async fn exec(pool: &PgPool, sql: &str, args: Value) -> Result<u64> {
    let q = sqlx::query(sql);
    Ok(if sql.contains("$1") {
        q.bind(sqlx::types::Json(args)).execute(pool).await?
    } else {
        q.execute(pool).await?
    }
    .rows_affected())
}
pub async fn tx_exec(tx: &mut Transaction<'_, Postgres>, sql: &str, args: Value) -> Result<u64> {
    let q = sqlx::query(sql);
    Ok(if sql.contains("$1") {
        q.bind(sqlx::types::Json(args)).execute(&mut **tx).await?
    } else {
        q.execute(&mut **tx).await?
    }
    .rows_affected())
}
// All SQL identifiers come from the checked-in model metadata, never a request.
pub async fn save_tx(
    tx: &mut Transaction<'_, Postgres>,
    table: &str,
    record: &Value,
) -> Result<Value> {
    let allowed = defaults(table);
    let keys: Vec<_> = record
        .as_object()
        .ok_or_else(|| anyhow!("Record invalid"))?
        .keys()
        .filter(|k| allowed.get(k.as_str()).is_some())
        .cloned()
        .collect();
    if keys.is_empty() {
        return Err(anyhow!("Record kosong"));
    }
    let cols = keys.join(", ");
    let statement = if id(record) > 0 {
        let assignments = keys
            .iter()
            .map(|k| format!("{k}=r.{k}"))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "UPDATE {table} AS t SET {assignments} FROM jsonb_populate_record(NULL::{table}, $1::jsonb) r WHERE t.id=($1->>'id')::integer RETURNING to_jsonb(t)"
        )
    } else {
        let vals = keys
            .iter()
            .map(|k| format!("r.{k}"))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "INSERT INTO {table} ({cols}) SELECT {vals} FROM jsonb_populate_record(NULL::{table}, $1::jsonb) r RETURNING to_jsonb({table})"
        )
    };
    Ok(sqlx::query_scalar::<_, Value>(&statement)
        .bind(sqlx::types::Json(record))
        .fetch_one(&mut **tx)
        .await?)
}
pub async fn save(pool: &PgPool, table: &str, record: &Value) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let value = save_tx(&mut tx, table, record).await?;
    tx.commit().await?;
    Ok(value)
}
pub async fn audit_tx(
    tx: &mut Transaction<'_, Postgres>,
    user: &Value,
    action: &str,
    entity: &str,
    entity_id: i64,
    description: &str,
    headers: &axum::http::HeaderMap,
) -> Result<()> {
    let mut entry = defaults("audit_logs");
    entry["user_id"] = user["id"].clone();
    entry["user_email"] = user["email"].clone();
    entry["user_name"] = json!(text(user, "name"));
    entry["user_bidang"] = json!(text(user, "bidang"));
    entry["action"] = json!(action);
    entry["entity"] = json!(entity);
    entry["entity_id"] = json!(entity_id.to_string());
    entry["description"] = json!(description);
    entry["ip_address"] = json!(
        headers
            .get("x-simetri-peer")
            .and_then(|x| x.to_str().ok())
            .unwrap_or("")
    );
    entry["user_agent"] = json!(
        headers
            .get("user-agent")
            .and_then(|x| x.to_str().ok())
            .unwrap_or("")
    );
    save_tx(tx, "audit_logs", &entry).await?;
    Ok(())
}
pub async fn save_audited(
    pool: &PgPool,
    table: &str,
    record: &Value,
    user: &Value,
    entity: &str,
    headers: &axum::http::HeaderMap,
) -> Result<Value> {
    let mut tx = pool.begin().await?;
    // Serialize default-document changes, including concurrent requests.
    if table == "dokumen_perencanaans" && record["is_default"] == true {
        tx_exec(&mut tx, "SELECT pg_advisory_xact_lock(73646301)", json!({})).await?;
        tx_exec(
            &mut tx,
            "UPDATE dokumen_perencanaans SET is_default=false",
            json!({}),
        )
        .await?;
    }
    let value = save_tx(&mut tx, table, record).await?;
    audit_tx(
        &mut tx,
        user,
        if id(record) > 0 { "UPDATE" } else { "CREATE" },
        entity,
        id(&value),
        &format!("Simpan {entity}"),
        headers,
    )
    .await?;
    tx.commit().await?;
    Ok(value)
}
pub fn decorate(mut v: Value) -> Value {
    if !v.is_object() {
        return v;
    }
    if v.get("role").is_some() {
        let role = text(&v, "role").to_owned();
        let name = if text(&v, "name").is_empty() {
            text(&v, "email")
        } else {
            text(&v, "name")
        }
        .to_owned();
        v["is_admin"] = json!(role == "admin");
        v["is_user_bidang"] = json!(role == "user_bidang");
        v["is_user_opd"] = json!(role == "user_opd");
        v["display_name"] = json!(name);
        v["initial"] = json!(
            name.chars()
                .next()
                .unwrap_or('?')
                .to_uppercase()
                .to_string()
        );
    }
    if v.get("tahun_awal").is_some() {
        let a = v["tahun_awal"].to_string();
        let b = v["tahun_akhir"].to_string();
        v["rentang_tahun"] = json!(if a == b { a } else { format!("{a} – {b}") });
        v["is_tingkat_kota"] = json!(v["opd_id"].is_null());
        v["label_cakupan"] = json!(if v["opd_id"].is_null() {
            "Tingkat Kota"
        } else {
            "Tingkat OPD"
        });
    }
    for (start, end, label) in [
        ("waktu_mulai", "waktu_selesai", "rentang_waktu"),
        ("jam_mulai", "jam_selesai", "rentang_jam"),
    ] {
        if v.get(start).is_some() {
            let a = text(&v, start);
            let b = text(&v, end);
            v[label] = json!(if a.is_empty() {
                "Sehari penuh".to_owned()
            } else if b.is_empty() {
                a.to_owned()
            } else {
                format!("{a} – {b}")
            });
        }
    }
    if v.get("tanggal_kejadian").is_some() {
        v["tanggal_format"] = json!(crate::views::format_date(
            text(&v, "tanggal_kejadian"),
            "%d %B %Y"
        ));
    }
    if v.get("tipe_lampiran").is_some() {
        let link = v["tipe_lampiran"] == "link_eksternal";
        v["is_link"] = json!(link);
        v["is_file"] = json!(!link);
        v["display_url"] = v[if link {
            "external_url"
        } else {
            "g_drive_web_view_link"
        }]
        .clone();
    }
    if v.get("file_size").is_some() || v.get("size_bytes").is_some() {
        let n = v["file_size"]
            .as_u64()
            .or(v["size_bytes"].as_u64())
            .unwrap_or(0);
        v["size_display"] = json!(if n < 1024 {
            format!("{n} B")
        } else if n < 1048576 {
            format!("{:.1} KB", n as f64 / 1024.)
        } else {
            format!("{:.1} MB", n as f64 / 1048576.)
        });
    }
    if v.get("kategori").is_some() {
        v["label_kategori"] = json!(
            text(&v, "kategori")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    v
}
pub const DOCUMENT_SCOPE: &str = "(d.is_active AND (($1->>'role')='admin' OR (($1->>'role')='user_bidang' AND d.opd_id IS NULL) OR (($1->>'role')='user_opd' AND d.opd_id=($1->>'opd_id')::integer)))";
pub fn can_access_document(user: &Value, document: &Value) -> bool {
    user["role"] == "admin"
        || (document["is_active"] == true
            && ((user["role"] == "user_bidang" && document["opd_id"].is_null())
                || (user["role"] == "user_opd"
                    && !user["opd_id"].is_null()
                    && document["opd_id"] == user["opd_id"])))
}
pub async fn seed(pool: &PgPool, admin: &str) -> Result<()> {
    for record in constants("MASTER_BIDANG_DATA").as_array().unwrap() {
        exec(pool,"INSERT INTO master_bidangs (kode,nama,deskripsi) VALUES ($1->>'kode',$1->>'nama',$1->>'deskripsi') ON CONFLICT (kode) DO NOTHING",record.clone()).await?;
    }
    for record in constants("MASTER_JENIS_KEJADIAN_DATA").as_array().unwrap() {
        exec(pool,"INSERT INTO master_jenis_kejadians (nama,kategori,warna_badge,urutan) VALUES ($1->>'nama',$1->>'kategori',$1->>'warna_badge',($1->>'urutan')::integer) ON CONFLICT (nama) DO NOTHING",record.clone()).await?;
    }
    if !admin.trim().is_empty() {
        let mut record = defaults("users");
        record["email"] = json!(admin.trim().to_lowercase());
        record["role"] = json!("admin");
        record["name"] = json!("Administrator");
        if rows(
            pool,
            "SELECT id FROM users WHERE email=$1->>'email'",
            record.clone(),
        )
        .await?
        .is_empty()
        {
            save(pool, "users", &record).await?;
        }
    }
    Ok(())
}
