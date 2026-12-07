use chrono::NaiveDate;
use serde_json::json;
use simetri_rust::{auth, config::Config, db, messaging, views, web::parse_money};

#[test]
fn access_matrix_matches_original_document_scope() {
    let admin = json!({"role":"admin"});
    let bidang = json!({"role":"user_bidang"});
    let opd = json!({"role":"user_opd","opd_id":1});
    let no_opd = json!({"role":"user_opd","opd_id":null});
    let city = json!({"is_active":true,"opd_id":null});
    let own = json!({"is_active":true,"opd_id":1});
    let other = json!({"is_active":true,"opd_id":2});
    let inactive = json!({"is_active":false,"opd_id":1});
    for d in [&city, &own, &other, &inactive] {
        assert!(db::can_access_document(&admin, d));
    }
    assert!(db::can_access_document(&bidang, &city));
    assert!(!db::can_access_document(&bidang, &own));
    assert!(db::can_access_document(&opd, &own));
    for d in [&city, &other, &inactive] {
        assert!(!db::can_access_document(&opd, d));
    }
    for d in [&city, &own, &other] {
        assert!(!db::can_access_document(&no_opd, d));
    }
    assert!(!db::can_access_document(&json!({"role":"unknown"}), &city));
}
#[test]
fn deployment_paths_and_https_requirements() {
    let mut c = Config::development();
    c.server_url = "https://example.test/simetri".into();
    assert!(c.validate().is_err());
    c.secure = true;
    c.validate().unwrap();
    assert_eq!(c.root_path, "/simetri");
    assert_eq!(c.url("/login"), "/simetri/login");
    assert_eq!(
        c.google_redirect,
        "https://example.test/simetri/oauthcallback"
    );
    for p in [
        "//evil.test",
        "/bad?x=1",
        "/a/../b",
        "/<bad>",
        "/bad\r\nheader",
    ] {
        let mut c = Config::development();
        c.root_path = p.into();
        assert!(c.validate().is_err(), "{p}");
    }
    let mut c = Config::development();
    c.server_url = "http://localhost:8001/one".into();
    c.root_path = "/two".into();
    assert!(c.validate().is_err());
}
#[test]
fn signed_tokens_reject_tampering_expiry_and_wrong_key() {
    let token = auth::token("test-secret", "42", "a@example.test", 60).unwrap();
    assert_eq!(auth::verify("test-secret", &token).unwrap().sub, "42");
    assert!(auth::verify("other", &token).is_none());
    assert!(auth::verify("test-secret", &format!("{token}x")).is_none());
    let expired = auth::token("test-secret", "42", "a@example.test", -1).unwrap();
    assert!(auth::verify("test-secret", &expired).is_none());
    assert!(auth::verify("test-secret:oauth", &token).is_none());
}
#[test]
fn whatsapp_commands_phone_matching_and_literal_search() {
    let mut config = Config::development();
    assert_eq!(config.wa_mode, "native");
    config.wa_mode = "unknown".into();
    assert!(config.validate().is_err());
    config.wa_mode = "native".into();
    config.wa_session_dir.clear();
    assert!(config.validate().is_err());
    for p in [
        "081234567890",
        "+6281234567890",
        "6281234567890@s.whatsapp.net",
        "6281234567890:23@s.whatsapp.net",
    ] {
        assert_eq!(messaging::normalize_phone(p), "6281234567890");
    }
    assert_eq!(
        messaging::parse_search("!SIMETRI-CARI “Rapat RKPD”").unwrap(),
        "Rapat RKPD"
    );
    assert!(messaging::parse_search("simetri-cari \"belum ditutup").is_err());
    assert!(messaging::parse_search("simetri-carikan rapat").is_err());
    assert!(messaging::parse_search("simetri-cari").is_err());
    assert!(messaging::parse_search(&format!("simetri-cari {}", "a".repeat(201))).is_err());
    assert_eq!(
        simetri_rust::chatbot::literal_pattern("50%_!"),
        "%50!%!_!!%"
    );
}
#[test]
fn agenda_dates_handle_rollovers_and_indonesian_months() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
    assert_eq!(
        messaging::parse_agenda("simetri-agenda besok", today).unwrap(),
        NaiveDate::from_ymd_opt(2027, 1, 1).unwrap()
    );
    for input in [
        "simetri-agenda tanggal 29-10-2026",
        "simetri-agenda 2026/10/29",
        "simetri-agenda 29 Oktober 2026",
        "simetri-agenda tgl: 29.10.2026",
    ] {
        assert_eq!(
            messaging::parse_agenda(input, today).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 29).unwrap()
        );
    }
    assert!(messaging::parse_agenda("simetri-agenda 31 Februari 2026", today).is_err());
}
#[test]
fn monetary_values_keep_decimal_precision() {
    for (raw, expected) in [
        ("Rp 1.234.567,89", "1234567.89"),
        ("1234567.89", "1234567.89"),
        ("1.234.567", "1234567"),
        ("9007199254740993.25", "9007199254740993.25"),
    ] {
        assert_eq!(parse_money(raw).unwrap().to_string(), expected);
    }
    assert!(parse_money("-1").is_err());
    assert!(parse_money("abc").is_err());
    assert_eq!(
        views::rupiah(minijinja::Value::from("1234567.89")),
        "Rp 1.234.568"
    );
}
#[test]
fn archive_metadata_and_html_plaintext() {
    let user = json!({"id":5,"name":"Herry"});
    let record = messaging::parse_archive(
        "arsipkan Surat Keluar perihal: Undangan RKPD nomor: 123/ABC tanggal: 29-10-2026",
        &user,
        "628123",
        false,
        None,
    );
    assert_eq!(record["jenis_surat"], "Surat Keluar");
    assert_eq!(record["nomor_surat"], "123/ABC");
    assert_eq!(record["tanggal_surat"], "2026-10-29");
    assert_eq!(record["perihal"], "Undangan RKPD");
    assert_eq!(
        messaging::plain("<p>Rapat&nbsp;<b>RKPD</b> &amp; OPD</p>", 100),
        "Rapat RKPD & OPD"
    );
}
