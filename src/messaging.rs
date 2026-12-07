use crate::{
    AppState, db, drive, sqlx,
    web::{Error, ResponseResult, Upload},
};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use base64::Engine;
use chrono::{Duration as Days, NaiveDate};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

#[derive(Default)]
pub struct Sessions {
    seen: HashMap<String, Instant>,
    senders: HashMap<String, Arc<Mutex<SenderSession>>>,
}
#[derive(Default)]
struct SenderSession {
    active: Option<(String, i64, Instant, bool)>,
    pending: Option<(Value, Instant)>,
    media: Vec<(Upload, String, Instant)>,
}
pub fn normalize_phone(raw: &str) -> String {
    let raw = raw
        .split('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    let digits = raw.chars().filter(char::is_ascii_digit).collect::<String>();
    if let Some(rest) = digits.strip_prefix('0') {
        format!("62{rest}")
    } else if digits.starts_with('8') {
        format!("62{digits}")
    } else {
        digits
    }
}
pub fn plain(s: &str, max: usize) -> String {
    static TAGS: OnceLock<regex::Regex> = OnceLock::new();
    let no_tags = TAGS
        .get_or_init(|| regex::Regex::new(r"<[^>]*>").unwrap())
        .replace_all(s, " ");
    let text = no_tags
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() > max {
        format!(
            "{}…",
            text.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    } else {
        text
    }
}
pub fn command<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let clean = text.trim().trim_start_matches(['!', '/', '#']);
    if clean.len() < name.len() || !clean.get(..name.len())?.eq_ignore_ascii_case(name) {
        return None;
    }
    let rest = &clean[name.len()..];
    if rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}
pub fn parse_search(text: &str) -> Result<String, String> {
    let mut query = command(text, "simetri-cari")
        .ok_or("Gunakan simetri-cari \"kata kunci\"")?
        .trim();
    for (a, b) in [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')] {
        if query.starts_with(a) {
            if !query.ends_with(b) || query.chars().count() < 2 {
                return Err("Tanda kutip belum ditutup".into());
            }
            query = &query[a.len_utf8()..query.len() - b.len_utf8()];
            break;
        }
    }
    query = query.trim();
    if query.is_empty() || query.chars().count() > 200 {
        return Err("Gunakan simetri-cari \"kata kunci\" (1–200 karakter)".into());
    }
    Ok(query.to_owned())
}
pub fn parse_agenda(text: &str, today: NaiveDate) -> Result<NaiveDate, String> {
    let raw = command(text, "simetri-agenda")
        .unwrap_or(text)
        .trim()
        .to_lowercase();
    let raw = raw
        .strip_prefix("tanggal")
        .or_else(|| raw.strip_prefix("tgl"))
        .unwrap_or(&raw)
        .trim_start_matches([' ', ':', '='])
        .trim_matches(['"', '\'', '“', '”', '‘', '’']);
    match raw {
        "" | "hari ini" | "hariini" | "today" => return Ok(today),
        "besok" | "tomorrow" => return Ok(today + Days::days(1)),
        "kemarin" | "yesterday" => return Ok(today - Days::days(1)),
        "lusa" => return Ok(today + Days::days(2)),
        _ => {}
    }
    let normalized = raw.replace(['/', '.'], "-");
    for f in ["%Y-%m-%d", "%d-%m-%Y"] {
        if let Ok(date) = NaiveDate::parse_from_str(&normalized, f) {
            return Ok(date);
        }
    }
    let words = raw.split_whitespace().collect::<Vec<_>>();
    if words.len() == 3 {
        let months = [
            &["januari", "jan"][..],
            &["februari", "feb"],
            &["maret", "mar"],
            &["april", "apr"],
            &["mei"],
            &["juni", "jun"],
            &["juli", "jul"],
            &["agustus", "agu", "agt"],
            &["september", "sep"],
            &["oktober", "okt"],
            &["november", "nov"],
            &["desember", "des"],
        ];
        if let (Some(month), Ok(day), Ok(year)) = (
            months.iter().position(|m| m.contains(&words[1])),
            words[0].parse(),
            words[2].parse(),
        ) && let Some(date) = NaiveDate::from_ymd_opt(year, month as u32 + 1, day)
        {
            return Ok(date);
        }
    }
    Err(
        "Tanggal tidak valid. Gunakan simetri-agenda hari ini, besok, YYYY-MM-DD atau DD-MM-YYYY"
            .into(),
    )
}
pub async fn webhook(s: &AppState, input: Value, headers: &HeaderMap) -> ResponseResult {
    if s.config.wa_mode != "gateway" {
        return Err(Error::missing());
    }
    if !s.config.wa_user.is_empty() || !s.config.wa_password.is_empty() {
        let expected = format!("{}:{}", s.config.wa_user, s.config.wa_password);
        let actual = headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Basic "))
            .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
            .unwrap_or_default();
        if !bool::from(expected.as_bytes().ct_eq(&actual)) {
            return Ok((
                StatusCode::UNAUTHORIZED,
                Json(json!({"status":"error","message":"Unauthorized"})),
            )
                .into_response());
        }
    }
    handle_message(s, input, headers, None).await
}

/// Called only by the authenticated library event stream or the gateway wrapper.
pub(crate) async fn handle_message(
    s: &AppState,
    input: Value,
    headers: &HeaderMap,
    native: Option<&whatsapp_rust::bot::MessageContext>,
) -> ResponseResult {
    if !input.is_object() {
        return Err(Error::bad("Payload harus berupa objek JSON"));
    }
    if input["event"] != "message" || input["payload"]["is_from_me"] == true {
        return Ok(Json(json!({"status":"ignored"})).into_response());
    }
    let payload = &input["payload"];
    let phone = first(payload, &["from", "chat_id"]);
    let clean = normalize_phone(phone);
    // Group events never identify an individual authorized actor.
    if phone.contains("@g.us")
        || db::text(payload, "chat_id").contains("@g.us")
        || payload["is_group"] == true
    {
        return Ok(Json(json!({"status":"ignored","search":{"status":"ignored_group"},"agenda":{"status":"ignored_group"}})).into_response());
    }
    if clean.is_empty() {
        return Err(Error::bad("Pengirim tidak valid"));
    }
    let message_id = first(payload, &["id", "message_id"]);
    let dedup = format!("{}:{phone}:{message_id}", first(&input, &["device_id"]));
    let lock = {
        let mut sessions = s.wa.lock().await;
        sessions
            .seen
            .retain(|_, t| t.elapsed() < Duration::from_secs(3600));
        if !message_id.is_empty() && sessions.seen.contains_key(&dedup) {
            return Ok(Json(json!({"status":"ignored","message":"Duplicate message ID (already processed)","message_id":message_id})).into_response());
        }
        if sessions.seen.len() > 10000
            && let Some(old) = sessions
                .seen
                .iter()
                .min_by_key(|(_, t)| **t)
                .map(|(k, _)| k.clone())
        {
            sessions.seen.remove(&old);
        }
        if !message_id.is_empty() {
            sessions.seen.insert(dedup.clone(), Instant::now());
        }
        sessions.senders.retain(|_, lock| {
            Arc::strong_count(lock) > 1
                || lock.try_lock().is_err()
                || lock.try_lock().is_ok_and(|v| {
                    v.active
                        .as_ref()
                        .is_some_and(|(_, _, t, _)| t.elapsed() < Duration::from_secs(120))
                        || v.pending
                            .as_ref()
                            .is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(120))
                        || v.media
                            .iter()
                            .any(|(_, _, t)| t.elapsed() < Duration::from_secs(120))
                })
        });
        sessions.senders.entry(clean.clone()).or_default().clone()
    };
    let mut session = lock.lock().await;
    if session
        .active
        .as_ref()
        .is_some_and(|(_, _, t, _)| t.elapsed() > Duration::from_secs(120))
    {
        session.active = None;
    }
    if session
        .pending
        .as_ref()
        .is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(120))
    {
        session.pending = None;
    }
    session
        .media
        .retain(|(_, _, t)| t.elapsed() < Duration::from_secs(120));
    let device = if db::text(&input, "device_id").is_empty() {
        &s.config.wa_device
    } else {
        db::text(&input, "device_id")
    };
    let processed = process(s, payload, &clean, device, headers, &mut session, native).await;
    let (key, result) = match processed {
        Ok(v) => v,
        Err(e) => {
            if !message_id.is_empty() {
                s.wa.lock().await.seen.remove(&dedup);
            }
            return Err(e);
        }
    };
    let reply = db::text(&result, "reply");
    let delivery = if reply.is_empty() {
        Value::Null
    } else {
        if let Some(ctx) = native {
            let sent = match tokio::time::timeout(Duration::from_secs(30), ctx.reply(reply)).await {
                Ok(Ok(_)) => true,
                _ => {
                    tracing::warn!("Pengiriman balasan WhatsApp langsung gagal");
                    false
                }
            };
            json!({"success":sent,"http_code":0})
        } else {
            send(s, phone, reply, device).await
        }
    };
    let mut response = json!({"status":"success","message":"Webhook diterima","event":input["event"],"timestamp":db::now().format("%Y-%m-%d %H:%M:%S").to_string()});
    let legacy_key = match key {
        "search_result" => "search",
        "agenda_result" => "agenda",
        "kejadian_result" => "kejadian",
        _ => "archive",
    };
    let mut summary = json!({});
    for field in [
        "status",
        "arsip_count",
        "kejadian_count",
        "count",
        "target_date",
        "surat_id",
        "kejadian_id",
        "dokumen_id",
        "attachments",
        "id",
    ] {
        if let Some(value) = result.get(field) {
            summary[field] = value.clone();
        }
    }
    // Only the registered WhatsApp recipient receives reply content. Never return it
    // to the webhook caller, who may provide a forged sender in a public payload.
    response[legacy_key] = summary;
    if !delivery.is_null() {
        response["auto_reply"] =
            json!({"sent":delivery["success"],"http_code":delivery["http_code"]});
    }
    Ok(Json(response).into_response())
}
fn first<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|k| v[*k].as_str().filter(|s| !s.is_empty()))
        .unwrap_or("")
}
async fn user_by_phone(s: &AppState, phone: &str) -> anyhow::Result<Option<Value>> {
    let users=db::rows(&s.pool,"SELECT u.*,to_jsonb(o) AS opd FROM users u LEFT JOIN ta_opd o ON o.id_sub_pd=u.opd_id WHERE u.is_active=true AND coalesce(u.no_hp,'')!=''",json!({})).await?;
    let mut matched = users
        .into_iter()
        .filter(|u| normalize_phone(db::text(u, "no_hp")) == phone);
    let user = matched.next();
    if matched.next().is_some() {
        return Ok(None);
    }
    Ok(user.map(db::decorate))
}
async fn process(
    s: &AppState,
    p: &Value,
    phone: &str,
    device: &str,
    h: &HeaderMap,
    session: &mut SenderSession,
    native: Option<&whatsapp_rust::bot::MessageContext>,
) -> Result<(&'static str, Value), Error> {
    let text = first(p, &["body", "caption", "text"]);
    let search = command(text, "simetri-cari").is_some();
    let agenda = command(text, "simetri-agenda").is_some();
    let kejadian = command(text, "simetri").is_some();
    let archive = command(text, "arsipkan").is_some();
    let forwarded = is_forwarded(p, text);
    let key = if search {
        "search_result"
    } else if agenda {
        "agenda_result"
    } else if kejadian {
        "kejadian_result"
    } else {
        "archive_result"
    };
    if !search
        && !agenda
        && !kejadian
        && !archive
        && !forwarded
        && !has_media(p)
        && session.active.is_none()
    {
        return Ok((
            key,
            json!({"status":"ignored","reply":"Halo, saya bot SIMETRI. Gunakan simetri-cari [kata kunci], simetri-agenda [tanggal], arsipkan [perihal], atau simetri [alias dokumen] [uraian kejadian]."}),
        ));
    }
    let Some(user) = user_by_phone(s, phone).await? else {
        return Ok((
            key,
            json!({"status":"unauthorized","reply":"Akses ditolak. Nomor WhatsApp Anda belum terdaftar atau tidak aktif di Daftar Pengguna SIMETRI. Hubungi Administrator."}),
        ));
    };
    if search {
        return Ok((key, search_reply(s, &user, text).await?));
    }
    if agenda {
        return Ok((key, agenda_reply(s, &user, text).await?));
    }
    let quoted_cached = (archive || kejadian)
        && !db::text(p, "replied_to_id").is_empty()
        && session
            .media
            .iter()
            .any(|(_, id, _)| id == db::text(p, "replied_to_id"));
    let mut files = if quoted_cached {
        Vec::new()
    } else {
        if let Some(ctx) = native {
            crate::whatsapp::extract_media(ctx)
                .await
                .map_err(Error::from)?
        } else {
            extract_media(s, p, phone, device).await?
        }
    };
    if kejadian {
        let docs=db::rows(&s.pool,&format!("SELECT d.* FROM dokumen_perencanaans d WHERE {} ORDER BY d.is_default DESC,d.id DESC",db::DOCUMENT_SCOPE),json!({"role":user["role"],"opd_id":user["opd_id"]})).await?;
        let raw = command(text, "simetri").unwrap();
        let mut selected = None;
        for field in ["alias", "nama", "jenis"] {
            let mut candidates = docs
                .iter()
                .filter(|d| !db::text(d, field).is_empty())
                .collect::<Vec<_>>();
            candidates.sort_by_key(|d| std::cmp::Reverse(db::text(d, field).len()));
            for doc in candidates {
                let label = db::text(doc, field);
                if raw
                    .get(..label.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(label))
                {
                    let rest = &raw[label.len()..];
                    if rest.is_empty()
                        || rest.starts_with(|c: char| c.is_whitespace() || ":,.-".contains(c))
                    {
                        selected = Some((
                            doc,
                            rest.trim_start_matches(|c: char| {
                                c.is_whitespace() || ":,.-".contains(c)
                            }),
                        ));
                        break;
                    }
                }
            }
            if selected.is_some() {
                break;
            }
        }
        let Some((doc, description)) = selected else {
            return Ok((
                key,
                json!({"status":"unknown_document","reply":format!("Dokumen tidak ditemukan. Gunakan simetri [alias dokumen] [uraian kejadian].\nDokumen tersedia:\n{}",docs.iter().take(8).map(|d|format!("• {} — {}",db::text(d,"alias"),db::text(d,"nama"))).collect::<Vec<_>>().join("\n"))}),
            ));
        };
        if description.chars().filter(|c| c.is_alphanumeric()).count() < 3 {
            return Ok((
                key,
                json!({"status":"empty_uraian","reply":"Uraian kejadian belum diisi. Kirim simetri [alias dokumen] [uraian kejadian]."}),
            ));
        }
        files.extend(session.media.iter().map(|(f, _, _)| f.clone()));
        let mut record = db::defaults("kejadians");
        record["dokumen_id"] = doc["id"].clone();
        record["tanggal_kejadian"] = json!(db::now());
        record["waktu_mulai"] = json!(db::now().format("%H:%M").to_string());
        record["judul_kejadian"] = json!(
            description
                .lines()
                .next()
                .unwrap_or(description)
                .chars()
                .take(120)
                .collect::<String>()
        );
        record["uraian_kronologi"] = json!(description);
        record["jenis_kejadian"] = json!(detect_jenis(description));
        record["created_by_id"] = user["id"].clone();
        record["bidang_pj"] = json!(if user["role"] == "user_opd" {
            db::text(&user["opd"], "nama_pd")
        } else {
            db::text(&user, "bidang")
        });
        let migrate_from = session
            .active
            .as_ref()
            .filter(|(kind, _, _, automatic)| kind == "surat" && *automatic)
            .map(|(_, id, _, _)| *id);
        let saved =
            store_with_media(s, "kejadian", &record, &user, h, &files, migrate_from).await?;
        session.media.clear();
        session.active = Some(("kejadian".into(), db::id(&saved), Instant::now(), false));
        session.pending = None;
        return Ok((
            key,
            json!({"status":"success","kejadian_id":saved["id"],"dokumen_id":doc["id"],"reply":format!("Kejadian berhasil dicatat: {}\n{}/kronologi?dokumen_id={}",db::text(&saved,"judul_kejadian"),s.config.server_url,doc["id"])}),
        ));
    }
    let correction = regex::Regex::new(
        r"(?i)^(?:(?:ubah|ganti|koreksi|update)\s+)?(?:perihal|nomor|no\.?)(?:\s|[:=])",
    )
    .unwrap()
    .is_match(text.trim());
    if (archive || correction)
        && files.is_empty()
        && db::text(p, "replied_to_id").is_empty()
        && let Some((kind, id, _, _)) = &session.active
        && kind == "surat"
    {
        let mut r = db::get(&s.pool, "surat", *id).await?;
        if r["created_by_id"] != user["id"] && user["role"] != "admin" {
            return Err(Error::forbidden());
        }
        let parsed = parse_archive(text, &user, phone, forwarded, None);
        let number = regex_capture(
            text,
            r"(?i)(?:nomor\s+surat|nomor|no\.?)\s*[:=]?\s*([a-zA-Z0-9/._-]+)",
        );
        if let Some(n) = number {
            r["nomor_surat"] = json!(n);
        }
        if !correction
            || !regex::Regex::new(r"(?i)^(?:(?:ubah|ganti|koreksi|update)\s+)?(?:nomor|no\.?)")
                .unwrap()
                .is_match(text.trim())
        {
            r["perihal"] = parsed["perihal"].clone();
        }
        r["updated_at"] = json!(db::now());
        db::save_audited(&s.pool, "surat", &r, &user, "surat", h).await?;
        return Ok((
            key,
            json!({"status":"success","surat_id":id,"reply":"Metadata arsip berhasil diperbarui."}),
        ));
    }
    if archive {
        files.extend(session.media.iter().map(|(f, _, _)| f.clone()));
        let record = parse_archive(
            text,
            &user,
            phone,
            forwarded,
            files.first().map(|f| f.filename.as_str()),
        );
        if files.is_empty() {
            session.pending = Some((record, Instant::now()));
            return Ok((
                key,
                json!({"status":"pending_media","reply":"Keterangan arsip diterima. Kirim berkas dalam 2 menit, atau balas pesan berkas dengan perintah arsipkan."}),
            ));
        }
        let saved = store_with_media(s, "surat", &record, &user, h, &files, None).await?;
        session.media.clear();
        session.active = Some(("surat".into(), db::id(&saved), Instant::now(), false));
        session.pending = None;
        return Ok((key, archive_success(s, &saved, files.len())));
    }
    if !files.is_empty() {
        if let Some((kind, id, _, _)) = &session.active {
            let table = if kind == "kejadian" {
                "kejadians"
            } else {
                "surat"
            };
            let r = db::get(&s.pool, table, *id).await?;
            if r["created_by_id"] != user["id"] && user["role"] != "admin" {
                return Err(Error::forbidden());
            }
            if kind == "kejadian" {
                crate::web::document_access(s, &user, r["dokumen_id"].as_i64().unwrap_or(0))
                    .await?;
            }
            let saved = store_with_media(s, kind, &r, &user, h, &files, None).await?;
            return Ok((
                if kind == "kejadian" {
                    "kejadian_result"
                } else {
                    key
                },
                json!({"status":"success","id":saved["id"],"reply":format!("{} lampiran lanjutan berhasil ditambahkan.",files.len())}),
            ));
        }
        if let Some((pending, _)) = session.pending.as_ref() {
            let saved = store_with_media(s, "surat", pending, &user, h, &files, None).await?;
            session.pending = None;
            session.active = Some(("surat".into(), db::id(&saved), Instant::now(), false));
            return Ok((key, archive_success(s, &saved, files.len())));
        }
        if forwarded {
            let r = parse_archive(
                text,
                &user,
                phone,
                true,
                files.first().map(|f| f.filename.as_str()),
            );
            let saved = store_with_media(s, "surat", &r, &user, h, &files, None).await?;
            session.active = Some(("surat".into(), db::id(&saved), Instant::now(), true));
            return Ok((key, archive_success(s, &saved, files.len())));
        }
        // Cache at most 10 files / 50 MiB for this sender.
        let size = files.iter().map(|f| f.bytes.len()).sum::<usize>()
            + session
                .media
                .iter()
                .map(|(f, _, _)| f.bytes.len())
                .sum::<usize>();
        if session.media.len() + files.len() > 10 || size > 50 * 1024 * 1024 {
            return Err(Error::bad("Batas berkas sesi terlampaui"));
        }
        session.media.extend(
            files
                .into_iter()
                .map(|f| (f, first(p, &["id", "message_id"]).into(), Instant::now())),
        );
        return Ok((
            key,
            json!({"status":"pending_command","reply":"Berkas diterima. Kirim arsipkan [perihal surat] atau simetri [alias dokumen] [uraian kejadian] dalam 2 menit."}),
        ));
    }
    Ok((
        key,
        json!({"status":"ignored","reply":"Pesan diterima. Untuk pengarsipan, kirim berkas dan perintah arsipkan [perihal surat]."}),
    ))
}
fn archive_success(s: &AppState, r: &Value, count: usize) -> Value {
    json!({"status":"success","surat_id":r["id"],"attachments":count,"reply":format!("Arsip berhasil disimpan: {} ({} lampiran).\n{}/arsip?q={}",db::text(r,"perihal"),count,s.config.server_url,url_query(db::text(r,"nomor_surat")))})
}
pub async fn search_reply(s: &AppState, u: &Value, text: &str) -> anyhow::Result<Value> {
    let query = match parse_search(text) {
        Ok(q) => q,
        Err(e) => return Ok(json!({"status":"invalid_query","reply":e})),
    };
    let a = json!({"role":u["role"],"opd_id":u["opd_id"],"pattern":crate::chatbot::literal_pattern(&query)});
    let archives=db::rows(&s.pool,"SELECT id,perihal,tanggal_surat,nomor_surat,pihak FROM surat WHERE concat_ws(' ',nomor_surat,pihak,perihal,keterangan) ILIKE ($1->>'pattern') ESCAPE '!' ORDER BY tanggal_surat DESC,id DESC LIMIT 5",a.clone()).await?;
    let kronologi=db::rows(&s.pool,&format!("SELECT k.id,k.dokumen_id,k.judul_kejadian,k.uraian_kronologi,k.tanggal_kejadian,d.nama AS dokumen_nama FROM kejadians k JOIN dokumen_perencanaans d ON d.id=k.dokumen_id WHERE {} AND concat_ws(' ',k.judul_kejadian,k.uraian_kronologi,k.pihak_pengusul,k.hasil_pembahasan,k.dasar_dokumen_keputusan,d.nama) ILIKE ($1->>'pattern') ESCAPE '!' ORDER BY k.tanggal_kejadian DESC,k.id DESC LIMIT 5",db::DOCUMENT_SCOPE),a).await?;
    let mut lines = vec![format!("Hasil pencarian SIMETRI: *{}*", plain(&query, 200))];
    for row in &archives {
        lines.push(format!(
            "\n*Arsip #{}:* {}\n{} — {}\n{}/arsip?q={}",
            row["id"],
            plain(db::text(row, "perihal"), 180),
            db::text(row, "tanggal_surat"),
            plain(db::text(row, "nomor_surat"), 100),
            s.config.server_url,
            url_query(db::text(row, "nomor_surat"))
        ));
    }
    for row in &kronologi {
        lines.push(format!(
            "\n*Kronologi #{}:* {}\n{}\n{}/kronologi?dokumen_id={}&q={}",
            row["id"],
            plain(db::text(row, "judul_kejadian"), 180),
            plain(db::text(row, "uraian_kronologi"), 180),
            s.config.server_url,
            row["dokumen_id"],
            url_query(db::text(row, "judul_kejadian"))
        ));
    }
    if archives.is_empty() && kronologi.is_empty() {
        lines.push("Tidak ditemukan hasil yang sesuai.".into());
    }
    Ok(
        json!({"status":"success","reply":lines.join("\n"),"arsip_count":archives.len(),"kejadian_count":kronologi.len()}),
    )
}
fn url_query(s: &str) -> String {
    serde_urlencoded::to_string([("q", s)])
        .unwrap()
        .trim_start_matches("q=")
        .to_owned()
}
async fn agenda_reply(s: &AppState, u: &Value, text: &str) -> anyhow::Result<Value> {
    let date = match parse_agenda(text, db::now().date()) {
        Ok(d) => d,
        Err(e) => return Ok(json!({"status":"invalid_date","reply":e})),
    };
    let rows = db::rows(
        &s.pool,
        "SELECT * FROM agenda WHERE tanggal=($1->>'date')::date ORDER BY jam_mulai,id",
        json!({"date":date}),
    )
    .await?;
    let mut lines = vec![format!(
        "Halo *{}*,\n\n*AGENDA BAPPEDA KOTA TEGAL*\n{}",
        db::text(u, "display_name"),
        date.format("%d-%m-%Y")
    )];
    for (i, row) in rows.iter().enumerate() {
        let row = db::decorate(row.clone());
        lines.push(format!(
            "\n{}. *[{}] {}*\nWaktu: {} WIB\nTempat: {}\nBidang: {}\n{}",
            i + 1,
            db::text(&row, "kategori"),
            db::text(&row, "judul"),
            db::text(&row, "rentang_jam"),
            db::text(&row, "tempat"),
            db::text(&row, "bidang"),
            plain(db::text(&row, "keterangan"), 160)
        ));
    }
    if rows.is_empty() {
        lines.push("Tidak ada agenda kegiatan yang tercatat pada tanggal ini.".into());
    }
    Ok(json!({"status":"success","reply":lines.join("\n"),"count":rows.len(),"target_date":date}))
}
fn regex_capture(text: &str, pattern: &str) -> Option<String> {
    regex::Regex::new(pattern)
        .unwrap()
        .captures(text)
        .and_then(|c| c.get(1))
        .map(|c| c.as_str().trim().to_owned())
}
pub fn parse_archive(
    text: &str,
    user: &Value,
    phone: &str,
    forwarded: bool,
    filename: Option<&str>,
) -> Value {
    let lower = text.to_lowercase();
    let mut r = db::defaults("surat");
    let kind = if lower.contains("keluar") {
        "Surat Keluar"
    } else if regex::Regex::new(r"\b(sk|keputusan)\b")
        .unwrap()
        .is_match(&lower)
    {
        "Surat Keputusan"
    } else if regex::Regex::new(r"\b(peraturan|perwal|perda)\b")
        .unwrap()
        .is_match(&lower)
    {
        "Peraturan"
    } else if lower.contains("paparan") || lower.contains("materi") {
        "Materi Paparan"
    } else if lower.contains("dokumen lainnya") {
        "Dokumen Lainnya"
    } else if lower.contains("dokumen") {
        "Dokumen"
    } else {
        "Surat Masuk"
    };
    r["jenis_surat"] = json!(kind);
    r["tanggal_surat"] = json!(
        regex_capture(
            text,
            r"(?i)(?:tanggal|tgl)\s*[:=]?\s*(\d{4}-\d{1,2}-\d{1,2}|\d{1,2}[-/]\d{1,2}[-/]\d{4})"
        )
        .and_then(|s| parse_agenda(&s, db::now().date()).ok())
        .unwrap_or_else(|| db::now().date())
    );
    r["nomor_surat"] = json!(
        regex_capture(
            text,
            r"(?i)(?:nomor\s+surat|nomor|no\.?)\s*[:=]?\s*([a-zA-Z0-9/._-]+)"
        )
        .unwrap_or_else(|| format!(
            "WA/{}/{:08x}",
            db::now().format("%Y%m%d/%H%M%S"),
            rand::random::<u32>()
        ))
    );
    r["pihak"] = json!(
        regex_capture(
            text,
            r"(?i)(?:pengirim|penerima|pihak|dari|kepada)\s*[:=]?\s*([^\n,]+)"
        )
        .unwrap_or_else(|| db::text(user, "name").to_owned())
    );
    let perihal = regex_capture(text, r"(?i)(?:perihal|hal|tentang)\s*[:=]?\s*([^\n]+)").map(|s| {
        regex::Regex::new(r"(?i)\s+(?:nomor|no\.?|tanggal|tgl|dari|kepada|pihak)\s*[:=]?")
            .unwrap()
            .split(&s)
            .next()
            .unwrap_or(&s)
            .trim()
            .to_owned()
    });
    let rest = command(text, "arsipkan").unwrap_or(text).trim();
    let rest=regex::Regex::new(r"(?i)^(surat\s+masuk|surat\s+keluar|surat\s+keputusan|sk|dokumen|peraturan|materi\s+paparan)[\s:,]*").unwrap().replace(rest,"").to_string();
    r["perihal"] =
        json!(
            perihal
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| if rest.chars().count() >= 3 {
                    rest
                } else if let Some(name) = filename {
                    std::path::Path::new(name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Berkas WhatsApp")
                        .replace(['_', '-'], " ")
                } else {
                    format!("Arsip Surat dari {}", db::text(user, "name"))
                })
        );
    r["keterangan"] = json!(format!(
        "Diarsipkan {}via WhatsApp ({} - {}) pada {} WIB",
        if forwarded { "dari pesan terusan " } else { "" },
        db::text(user, "name"),
        phone,
        db::now().format("%d/%m/%Y %H:%M:%S")
    ));
    r["created_by_id"] = user["id"].clone();
    r
}
pub fn detect_jenis(s: &str) -> &'static str {
    let s = s.to_lowercase();
    for (words, label) in [
        (&["tapd"][..], "Rapat TAPD"),
        (&["musrenbang"], "Musrenbang"),
        (&["konsultasi publik", "fkp"], "Forum Konsultasi Publik"),
        (&["forum perangkat daerah", "fpd"], "Forum Perangkat Daerah"),
        (&["desk"], "Desk Bappeda"),
        (&["dprd", "pokir"], "Pokir (Pokok Pikiran DPRD)"),
        (&["asistensi"], "Asistensi"),
        (&["verifikasi"], "Verifikasi"),
        (&["evaluasi"], "Evaluasi"),
        (&["pagu"], "Perubahan Pagu"),
        (&["indikator", "target"], "Perubahan Indikator / Target"),
        (&["arahan pimpinan", "walikota", "sekda"], "Arahan Pimpinan"),
        (&["surat", "nota dinas"], "Surat Masuk/Keluar / Nota Dinas"),
        (
            &["rakor", "rapat"],
            "Rakor Teknis Pembangunan Antar OPD dan OPD-Lintas Sektoral",
        ),
    ] {
        if words.iter().any(|w| s.contains(w)) {
            return label;
        }
    }
    "Kejadian Penting Lainnya"
}
async fn store_with_media(
    s: &AppState,
    kind: &str,
    record: &Value,
    user: &Value,
    h: &HeaderMap,
    files: &[Upload],
    migrate_from: Option<i64>,
) -> Result<Value, Error> {
    let table = if kind == "kejadian" {
        "kejadians"
    } else {
        "surat"
    };
    let attachments = if kind == "kejadian" {
        "lampiran_kejadians"
    } else {
        "attachment_surat"
    };
    let mut tx = s.pool.begin().await?;
    let saved = db::save_tx(&mut tx, table, record).await?;
    let mut uploaded = Vec::new();
    let result: Result<(), Error> = async {
        if !files.is_empty() {
            let folder = drive::folder_for(s, kind, &saved).await?;
            for file in files {
                let remote = drive::upload(s, file, &folder).await?;
                uploaded.push(db::text(&remote, "id").to_owned());
                db::save_tx(
                    &mut tx,
                    attachments,
                    &drive::attachment(kind, db::id(&saved), user, file, &remote),
                )
                .await?;
            }
        }
        if let Some(surat) = migrate_from {
            migrate_forwarded(s, &mut tx, surat, db::id(&saved), user, h).await?;
        }
        db::audit_tx(
            &mut tx,
            user,
            if db::id(record) > 0 {
                "UPDATE"
            } else {
                "CREATE"
            },
            table,
            db::id(&saved),
            "Pencatatan melalui WhatsApp",
            h,
        )
        .await?;
        Ok(())
    }
    .await;
    if let Err(e) = result {
        drop(tx);
        for remote in uploaded {
            let _ = drive::delete(s, &remote).await;
        }
        return Err(e);
    }
    tx.commit().await?;
    Ok(saved)
}
async fn migrate_forwarded(
    s: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    surat: i64,
    kejadian: i64,
    u: &Value,
    h: &HeaderMap,
) -> Result<(), Error> {
    let old = db::get(&s.pool, "surat", surat).await?;
    if old["created_by_id"] != u["id"] {
        return Ok(());
    }
    let files = db::rows(
        &s.pool,
        "SELECT * FROM attachment_surat WHERE surat_id=($1->>'id')::integer",
        json!({"id":surat}),
    )
    .await?;
    for f in files {
        let mut r = db::defaults("lampiran_kejadians");
        r["kejadian_id"] = json!(kejadian);
        r["judul"] = f["filename"].clone();
        r["file_name"] = f["filename"].clone();
        r["mime_type"] = f["mime_type"].clone();
        r["file_size"] = f["size_bytes"].clone();
        r["g_drive_file_id"] = f["drive_file_id"].clone();
        r["g_drive_web_view_link"] = f["drive_link"].clone();
        db::save_tx(tx, "lampiran_kejadians", &r).await?;
    }
    db::tx_exec(
        tx,
        "DELETE FROM attachment_surat WHERE surat_id=($1->>'id')::integer",
        json!({"id":surat}),
    )
    .await?;
    db::tx_exec(
        tx,
        "UPDATE agenda SET surat_id=NULL WHERE surat_id=($1->>'id')::integer",
        json!({"id":surat}),
    )
    .await?;
    db::tx_exec(
        tx,
        "DELETE FROM surat WHERE id=($1->>'id')::integer",
        json!({"id":surat}),
    )
    .await?;
    db::audit_tx(
        tx,
        u,
        "UPDATE",
        "kejadian",
        kejadian,
        "Pindahkan lampiran arsip terusan WhatsApp",
        h,
    )
    .await?;
    Ok(())
}
pub fn is_forwarded(payload: &Value, text: &str) -> bool {
    let score = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(0)
            > 0
    };
    payload["forwarded"]==true || payload["is_forwarded"]==true || score(&payload["forwarding_score"])
    || payload["context_info"]["is_forwarded"]==true || score(&payload["context_info"]["forwarding_score"])
    || regex::Regex::new(r"(?i)^(?:\[(?:forwarded|diteruskan)\]|(?:forwarded|diteruskan)\s*:)|\b(?:terusan|forward(?:an)?)\b").unwrap().is_match(text.trim())
}
fn has_media(p: &Value) -> bool {
    [
        "file_path",
        "image_path",
        "media_path",
        "path",
        "url",
        "file_url",
        "image_url",
        "media_url",
        "image",
        "document",
        "video",
        "audio",
        "file",
        "media",
        "images",
        "documents",
        "videos",
        "files",
        "attachments",
        "media_list",
        "replied_to_id",
    ]
    .iter()
    .any(|k| !p[*k].is_null() && p[*k] != false && p[*k] != "")
}
fn candidates(value: &Value, name: Option<&str>, out: &mut Vec<(String, String)>) {
    match value {
        Value::String(s) if !s.is_empty() && s != "-" => {
            out.push((s.clone(), name.unwrap_or("").into()))
        }
        Value::Array(list) => {
            for item in list {
                candidates(item, name, out)
            }
        }
        Value::Object(map) => {
            let filename = first(value, &["filename", "file_name", "name"]);
            let filename = if filename.is_empty() {
                name
            } else {
                Some(filename)
            };
            for k in [
                "path",
                "file_path",
                "image_path",
                "media_path",
                "url",
                "file_url",
                "image_url",
                "media_url",
            ] {
                if let Some(v) = map.get(k) {
                    candidates(v, filename, out)
                }
            }
        }
        _ => {}
    }
}
fn gateway_base(s: &AppState) -> Result<reqwest::Url, Error> {
    let mut url =
        reqwest::Url::parse(&s.config.wa_url).map_err(|_| Error::bad("WA_API_URL tidak valid"))?;
    let prefix = url.path().split("/send").next().unwrap_or("").to_owned();
    url.set_path(&format!("{}/", prefix.trim_end_matches('/')));
    url.set_query(None);
    Ok(url)
}
async fn load_media(s: &AppState, target: &str, name: &str) -> Result<Upload, Error> {
    let fname = if name.is_empty() {
        target
            .split('?')
            .next()
            .and_then(|p| std::path::Path::new(p).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("berkas-whatsapp")
            .to_owned()
    } else {
        std::path::Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("berkas-whatsapp")
            .to_owned()
    };
    if !s.config.wa_media_dir.is_empty() {
        let base = tokio::fs::canonicalize(&s.config.wa_media_dir).await.ok();
        if let Some(base) = base {
            let target_path = std::path::Path::new(target);
            for path in [
                if target_path.is_absolute() {
                    target_path.to_owned()
                } else {
                    base.join(target_path)
                },
                base.join(target_path.file_name().unwrap_or_default()),
            ] {
                if let Ok(path) = tokio::fs::canonicalize(path).await
                    && path.starts_with(&base)
                    && tokio::fs::metadata(&path)
                        .await
                        .is_ok_and(|m| m.is_file() && m.len() <= 50 * 1024 * 1024)
                {
                    let bytes = tokio::fs::read(path).await.map_err(anyhow::Error::from)?;
                    return Ok(Upload {
                        filename: fname,
                        mime: guess_mime(target).into(),
                        bytes,
                    });
                }
            }
        }
    }
    let base = gateway_base(s)?;
    let url = base
        .join(target.trim_start_matches('/'))
        .map_err(|_| Error::bad("URL media tidak valid"))?;
    if url.origin() != base.origin() {
        return Err(Error::bad(
            "Media harus berasal dari server WhatsApp yang dikonfigurasi",
        ));
    }
    // Disable redirects so gateway credentials cannot be forwarded to another origin.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(anyhow::Error::from)?;
    let mut request = client.get(url);
    if !s.config.wa_user.is_empty() {
        request = request.basic_auth(&s.config.wa_user, Some(&s.config.wa_password));
    }
    let mut response = request
        .send()
        .await
        .map_err(anyhow::Error::from)?
        .error_for_status()
        .map_err(anyhow::Error::from)?;
    if response.status().is_redirection() {
        return Err(Error::bad("Redirect media tidak diizinkan"));
    }
    let mime = response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or(guess_mime(target))
        .to_owned();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(anyhow::Error::from)? {
        if bytes.len() + chunk.len() > 50 * 1024 * 1024 {
            return Err(Error::bad("Berkas WhatsApp maksimal 50 MiB"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err(Error::bad("Berkas WhatsApp kosong"));
    }
    Ok(Upload {
        filename: fname,
        mime,
        bytes,
    })
}
async fn extract_media(
    s: &AppState,
    p: &Value,
    phone: &str,
    device: &str,
) -> Result<Vec<Upload>, Error> {
    let mut candidates_list = Vec::new();
    let filename = first(p, &["filename", "file_name"]);
    for key in [
        "file_path",
        "image_path",
        "media_path",
        "path",
        "url",
        "file_url",
        "image_url",
        "media_url",
        "image",
        "document",
        "video",
        "audio",
        "file",
        "media",
        "images",
        "documents",
        "videos",
        "files",
        "attachments",
        "media_list",
    ] {
        candidates(&p[key], Some(filename), &mut candidates_list);
    }
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut size = 0;
    for (target, name) in candidates_list {
        if !seen.insert(target.clone()) {
            continue;
        }
        let file = load_media(s, &target, &name).await?;
        size += file.bytes.len();
        if files.len() >= 10 || size > 50 * 1024 * 1024 {
            return Err(Error::bad("Batas berkas WhatsApp terlampaui"));
        }
        files.push(file);
    }
    if files.is_empty() && has_media(p) {
        let message = first(p, &["replied_to_id", "id", "message_id"]);
        if !message.is_empty() {
            let mut url = gateway_base(s)?;
            url.path_segments_mut()
                .map_err(|_| Error::bad("WA_API_URL tidak valid"))?
                .pop_if_empty()
                .push("message")
                .push(message)
                .push("download");
            let mut request = s
                .http
                .get(url)
                .query(&[("phone", phone)])
                .header("X-Device-Id", device);
            if !s.config.wa_user.is_empty() {
                request = request.basic_auth(&s.config.wa_user, Some(&s.config.wa_password));
            }
            let reply = request
                .send()
                .await
                .map_err(anyhow::Error::from)?
                .error_for_status()
                .map_err(anyhow::Error::from)?;
            let data: Value = reply.json().await.map_err(anyhow::Error::from)?;
            let path = first(&data["results"], &["file_path", "url"]);
            let path = if path.is_empty() {
                first(&data, &["file_path", "url"])
            } else {
                path
            };
            if !path.is_empty() {
                files.push(load_media(s, path, first(&data["results"], &["filename"])).await?);
            }
        }
    }
    Ok(files)
}
fn guess_mime(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}
async fn send(s: &AppState, phone: &str, message: &str, device: &str) -> Value {
    let mut request = s
        .http
        .post(&s.config.wa_url)
        .timeout(Duration::from_secs(15))
        .header("X-Device-Id", device)
        .json(&json!({"phone":phone,"message":message}));
    if !s.config.wa_user.is_empty() {
        request = request.basic_auth(&s.config.wa_user, Some(&s.config.wa_password));
    }
    match request.send().await {
        Ok(response) => {
            json!({"success":response.status().is_success(),"http_code":response.status().as_u16()})
        }
        Err(e) => {
            tracing::warn!(error=%e,"Pengiriman balasan WhatsApp gagal");
            json!({"success":false,"http_code":0})
        }
    }
}
