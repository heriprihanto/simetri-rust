use anyhow::{Context, Result, bail};
use rand::{RngCore, rngs::OsRng};
use reqwest::Url;
use std::env;

#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub server_url: String,
    pub root_path: String,
    pub secret: String,
    pub secure: bool,
    pub database_url: String,
    pub google_id: String,
    pub google_secret: String,
    pub google_redirect: String,
    pub service_account: String,
    pub drive_parent: String,
    pub archive_folder: String,
    pub gallery_folder: String,
    pub gemini_key: String,
    pub gemini_model: String,
    pub wa_url: String,
    pub wa_mode: String,
    pub wa_session_dir: String,
    pub wa_device: String,
    pub wa_user: String,
    pub wa_password: String,
    pub wa_media_dir: String,
    pub initial_admin: String,
}

fn env_or(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

impl Config {
    pub fn load() -> Result<Self> {
        // Read only the current project's .env; never search the Python parent directory.
        if std::path::Path::new(".env").is_file() {
            dotenvy::from_path(".env")?;
        }
        let mut c = Self::development();
        c.host = env_or("HOST", "127.0.0.1");
        c.port = env_or("PORT", "8001").parse().context("PORT tidak valid")?;
        c.server_url = env_or("SERVER_URL", &format!("http://localhost:{}", c.port));
        c.root_path = env_or("ROOT_PATH", "");
        c.secret = env_or("SECRET_KEY", "");
        c.secure = matches!(env_or("COOKIE_SECURE", "false").as_str(), "true" | "1");
        c.google_id = env_or("GOOGLE_CLIENT_ID", "");
        c.google_secret = env_or("GOOGLE_CLIENT_SECRET", "");
        c.google_redirect = env_or("GOOGLE_REDIRECT_URI", "");
        c.service_account = env_or(
            "GOOGLE_SERVICE_ACCOUNT_FILE",
            "secrets/service_account.json",
        );
        c.drive_parent = env_or("GDRIVE_PARENT_FOLDER_ID", "");
        c.archive_folder = env_or("GDRIVE_ARSIP_FOLDER_NAME", &c.archive_folder);
        c.gallery_folder = env_or("GDRIVE_GALERI_FOLDER_NAME", &c.gallery_folder);
        c.gemini_key = env_or("GEMINI_API_KEY", "");
        c.gemini_model = env_or("GEMINI_MODEL", &c.gemini_model);
        c.wa_url = env_or("WA_API_URL", &c.wa_url);
        c.wa_mode = env_or("WA_MODE", &c.wa_mode);
        c.wa_session_dir = env_or("WA_SESSION_DIR", &c.wa_session_dir);
        c.wa_device = env_or("WA_DEVICE_ID", &c.wa_device);
        c.wa_user = env_or("WA_GATEWAY_USER", "");
        c.wa_password = env_or("WA_GATEWAY_PASSWORD", "");
        c.wa_media_dir = env_or("WA_MEDIA_DIR", "");
        if c.wa_media_dir.is_empty() {
            let storage = env_or("WA_STORAGE_PATH", "");
            if !storage.is_empty() {
                c.wa_media_dir = format!("{}/statics/media", storage.trim_end_matches('/'));
            }
        }
        c.initial_admin = env_or("INITIAL_ADMIN_EMAIL", "");
        c.database_url = match env::var("DATABASE_URL") {
            Ok(url) => url,
            Err(_) => {
                let mut url = Url::parse("postgresql://localhost/simetri_rust")?;
                url.set_host(Some(&env_or("DB_HOST", "127.0.0.1")))
                    .map_err(|_| anyhow::anyhow!("DB_HOST tidak valid"))?;
                url.set_port(Some(env_or("DB_PORT", "5432").parse()?))
                    .map_err(|_| anyhow::anyhow!("DB_PORT tidak valid"))?;
                url.set_username(&env_or("DB_USER", "postgres"))
                    .map_err(|_| anyhow::anyhow!("DB_USER tidak valid"))?;
                url.set_password(Some(&env_or("DB_PASSWORD", "")))
                    .map_err(|_| anyhow::anyhow!("DB_PASSWORD tidak valid"))?;
                url.set_path(&env_or("DB_NAME", "simetri_rust"));
                url.query_pairs_mut()
                    .append_pair("sslmode", &env_or("DB_SSLMODE", "prefer"));
                url.to_string()
            }
        };
        c.validate()?;
        Ok(c)
    }

    pub fn development() -> Self {
        let mut random = [0u8; 48];
        OsRng.fill_bytes(&mut random);
        Self {
            host: "127.0.0.1".into(),
            port: 8001,
            server_url: "http://localhost:8001".into(),
            root_path: String::new(),
            secret: random.iter().map(|b| format!("{b:02x}")).collect(),
            secure: false,
            database_url: "postgresql://localhost/simetri_rust".into(),
            google_id: String::new(),
            google_secret: String::new(),
            google_redirect: String::new(),
            service_account: "secrets/service_account.json".into(),
            drive_parent: String::new(),
            archive_folder: "ARSIP_SURAT_BAPPEDA".into(),
            gallery_folder: "GALERI_KEGIATAN_BAPPEDA".into(),
            gemini_key: String::new(),
            gemini_model: "gemini-3.5-flash".into(),
            wa_url: "http://localhost:3000/send/message".into(),
            wa_mode: "native".into(),
            wa_session_dir: "data/whatsapp".into(),
            wa_device: "Simetri".into(),
            wa_user: String::new(),
            wa_password: String::new(),
            wa_media_dir: String::new(),
            initial_admin: String::new(),
        }
    }

    pub fn validate(&mut self) -> Result<()> {
        if !matches!(self.wa_mode.as_str(), "native" | "gateway" | "disabled") {
            bail!("WA_MODE harus native, gateway, atau disabled");
        }
        if self.wa_mode == "native" && self.wa_session_dir.trim().is_empty() {
            bail!("WA_SESSION_DIR wajib diisi untuk mode native");
        }
        let public = Url::parse(&self.server_url).context("SERVER_URL tidak valid")?;
        if !matches!(public.scheme(), "http" | "https")
            || public.host_str().is_none()
            || public.query().is_some()
            || public.fragment().is_some()
            || !public.username().is_empty()
            || public.password().is_some()
        {
            bail!("SERVER_URL harus berupa URL HTTP(S) tanpa kredensial, query, atau fragment");
        }
        self.root_path = self.root_path.trim_end_matches('/').into();
        let path = public.path().trim_end_matches('/');
        if self.root_path.is_empty() {
            self.root_path = path.into();
        }
        if !self.root_path.is_empty()
            && (!self.root_path.starts_with('/')
                || self.root_path.starts_with("//")
                || self
                    .root_path
                    .chars()
                    .any(|c| c.is_control() || "?#\"'<>\\".contains(c))
                || self.root_path.split('/').any(|s| matches!(s, "." | "..")))
        {
            bail!("ROOT_PATH tidak valid");
        }
        if !path.is_empty() && path != self.root_path {
            bail!("Path SERVER_URL harus sama dengan ROOT_PATH");
        }
        self.server_url = format!(
            "{}{}",
            public.origin().ascii_serialization(),
            self.root_path
        );
        if self.google_redirect.is_empty() {
            self.google_redirect = format!("{}/oauthcallback", self.server_url);
        }
        if public.scheme() == "https" {
            if !self.secure
                || self.secret.len() < 32
                || self.secret == "simetri_bappeda_kota_tegal_super_secret_key_2026"
            {
                bail!(
                    "HTTPS memerlukan COOKIE_SECURE=true dan SECRET_KEY acak minimal 32 karakter"
                );
            }
            if ![
                format!("{}/oauthcallback", self.server_url),
                format!("{}/auth/google", self.server_url),
            ]
            .contains(&self.google_redirect)
            {
                bail!("GOOGLE_REDIRECT_URI harus mengarah ke callback aplikasi");
            }
        }
        if self.secret.is_empty() {
            self.secret = Self::development().secret;
        }
        Ok(())
    }

    pub fn url(&self, path: &str) -> String {
        format!(
            "{}{}",
            self.root_path,
            if path.starts_with('/') {
                path.to_owned()
            } else {
                format!("/{path}")
            }
        )
    }
    pub fn cookie_path(&self) -> &str {
        if self.root_path.is_empty() {
            "/"
        } else {
            &self.root_path
        }
    }
}
