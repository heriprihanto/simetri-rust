//! Embedded WhatsApp companion. The web server and bot share one Tokio runtime.
use crate::{AppState, messaging, web::Upload};
use anyhow::{Context, Result, bail};
use rand::{RngCore, rngs::OsRng};
use serde_json::{Value, json};
use std::{
    fs::File,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use whatsapp_rust::{
    bot::{Bot, BotHandle, MessageContext},
    download::{DownloadLimits, Downloadable},
    prelude::{MessageExt, SqliteStore},
    store::StoreRelease,
    waproto::whatsapp as wa,
};

#[derive(Default)]
struct Runtime {
    handle: Option<BotHandle>,
    release: Option<StoreRelease>,
    lock_file: Option<File>,
}

#[derive(Default)]
struct Status {
    phase: String,
    qr: Option<(String, Instant, Duration)>,
    revision: u64,
}

pub struct WhatsApp {
    runtime: Mutex<Runtime>,
    status: Arc<Mutex<Status>>,
    needs_reset: Arc<AtomicBool>,
    pub action_token: String,
}

impl Default for WhatsApp {
    fn default() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Self {
            runtime: Mutex::new(Runtime::default()),
            status: Arc::new(Mutex::new(Status {
                phase: "stopped".into(),
                ..Default::default()
            })),
            needs_reset: Arc::new(AtomicBool::new(false)),
            action_token: bytes.iter().map(|b| format!("{b:02x}")).collect(),
        }
    }
}

impl WhatsApp {
    pub async fn start(&self, s: &AppState) -> Result<()> {
        if s.config.wa_mode != "native" {
            bail!("Koneksi langsung hanya tersedia pada WA_MODE=native");
        }
        let mut runtime = self.runtime.lock().await;
        self.stop_locked(&mut runtime).await?;
        let dir = Path::new(&s.config.wa_session_dir);
        tokio::fs::create_dir_all(dir)
            .await
            .context("Membuat direktori sesi WhatsApp")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
        }
        if runtime.lock_file.is_none() {
            let lock = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join("session.lock"))?;
            lock.try_lock()
                .context("Sesi WhatsApp sedang digunakan proses lain")?;
            runtime.lock_file = Some(lock);
        }
        if self.needs_reset.load(Ordering::Acquire) {
            erase_session(dir).await?;
            *s.wa.lock().await = Default::default();
            self.needs_reset.store(false, Ordering::Release);
        }
        let path = dir.join("session.db");
        let store =
            SqliteStore::open(path.to_str().context("Path sesi WhatsApp tidak valid")?).await?;
        let status = self.status.clone();
        let connected = self.status.clone();
        let logged_out = self.status.clone();
        let needs_reset = self.needs_reset.clone();
        let weak = Arc::downgrade(&s.0);
        let bot = Bot::builder()
            .with_backend(store)
            .with_event_delivery(whatsapp_rust::bot::EventDelivery::Ordered { capacity: 256 })
            .skip_history_sync()
            .on_qr_code(move |code, timeout| {
                let status = status.clone();
                async move {
                    let mut status = status.lock().await;
                    status.phase = "pairing".into();
                    status.revision += 1;
                    status.qr = Some((code, Instant::now(), timeout));
                }
            })
            .on_connected(move |_| {
                let status = connected.clone();
                async move {
                    let mut status = status.lock().await;
                    status.phase = "connected".into();
                    status.qr = None;
                }
            })
            .on_logged_out(move |_| {
                let status = logged_out.clone();
                needs_reset.store(true, Ordering::Release);
                async move {
                    let mut status = status.lock().await;
                    status.phase = "logged_out".into();
                    status.qr = None;
                }
            })
            .on_message(move |ctx| {
                let weak = weak.clone();
                async move {
                    if let Some(inner) = weak.upgrade()
                        && let Err(error) = receive(&AppState(inner), &ctx).await
                    {
                        tracing::warn!(error=%error, "Pemrosesan pesan WhatsApp langsung gagal");
                    }
                }
            })
            .build()
            .await?;
        *self.status.lock().await = Status {
            phase: "connecting".into(),
            ..Default::default()
        };
        runtime.release = Some(bot.client().store_release());
        runtime.handle = Some(bot.spawn());
        Ok(())
    }

    async fn stop_locked(&self, runtime: &mut Runtime) -> Result<()> {
        if let Some(handle) = runtime.handle.take() {
            let report = handle.shutdown().await;
            if !report.is_clean() {
                tracing::warn!(?report, "Shutdown WhatsApp belum bersih");
            }
        }
        if let Some(release) = runtime.release.as_ref() {
            tokio::time::timeout(Duration::from_secs(30), release.wait())
                .await
                .context(
                    "Penyimpanan WhatsApp masih digunakan; coba lagi setelah proses berhenti",
                )?;
            runtime.release = None;
        }
        let mut status = self.status.lock().await;
        status.phase = "stopped".into();
        status.qr = None;
        Ok(())
    }

    pub async fn stop(&self) -> Result<()> {
        self.stop_locked(&mut *self.runtime.lock().await).await
    }

    /// Unlink remotely, then erase local credentials only after all owners stop.
    pub async fn logout(&self, s: &AppState) -> Result<()> {
        let mut runtime = self.runtime.lock().await;
        if let Some(handle) = &runtime.handle {
            let report = handle.client().logout().await;
            if !matches!(
                report.deregistration,
                whatsapp_rust::DeregistrationOutcome::Confirmed
            ) {
                tracing::warn!(
                    ?report,
                    "Pelepasan perangkat WhatsApp belum dikonfirmasi server"
                );
            }
        }
        self.stop_locked(&mut runtime).await?;
        if runtime.lock_file.is_some() {
            erase_session(Path::new(&s.config.wa_session_dir)).await?;
            self.needs_reset.store(false, Ordering::Release);
        }
        *s.wa.lock().await = Default::default();
        Ok(())
    }

    pub async fn snapshot(&self, mode: &str) -> Value {
        let runtime = self.runtime.lock().await;
        let status = self.status.lock().await;
        let client = runtime.handle.as_ref().map(BotHandle::client);
        let connected = client
            .as_ref()
            .is_some_and(|c| c.is_logged_in() && c.is_socket_connected());
        let phase = if mode != "native" {
            mode
        } else if connected {
            "connected"
        } else if status.phase == "connected" {
            "reconnecting"
        } else {
            &status.phase
        };
        let remaining = status
            .qr
            .as_ref()
            .map(|(_, at, timeout)| timeout.saturating_sub(at.elapsed()).as_secs())
            .unwrap_or(0);
        json!({"mode":mode,"phase":phase,"phone":client.and_then(|c| c.pn()).map(|p|p.user.to_string()),"qr_available":remaining>0,"qr_revision":status.revision,"qr_seconds":remaining})
    }

    pub async fn qr_svg(&self) -> Result<Option<String>> {
        let status = self.status.lock().await;
        let Some((code, at, timeout)) = &status.qr else {
            return Ok(None);
        };
        if at.elapsed() >= *timeout {
            return Ok(None);
        }
        let qr = qrcode::QrCode::new(code.as_bytes())?;
        Ok(Some(
            qr.render::<qrcode::render::svg::Color>()
                .min_dimensions(320, 320)
                .build(),
        ))
    }
}

async fn erase_session(dir: &Path) -> Result<()> {
    for name in ["session.db", "session.db-wal", "session.db-shm"] {
        match tokio::fs::remove_file(dir.join(name)).await {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

async fn receive(s: &AppState, ctx: &MessageContext) -> Result<()> {
    let source = &ctx.info.source;
    // Restrict command execution to incoming personal chats. A LID is never a phone number.
    if source.is_from_me
        || source.is_group
        || ctx.info.is_status_stanza
        || !(source.chat.server.is_pn_family() || source.chat.server.is_lid_family())
    {
        return Ok(());
    }
    let base = ctx.message.get_base_message();
    if base.text_content().is_none() && base.get_caption().is_none() && media(base).is_none() {
        return Ok(());
    }
    let phone = if source.sender.server.is_pn_family() {
        source.sender.user.to_string()
    } else if let Some(alt) = source
        .sender_alt
        .as_ref()
        .filter(|j| j.server.is_pn_family())
    {
        alt.user.to_string()
    } else if let Some(entry) = ctx.client.get_lid_pn_entry(&source.sender).await? {
        entry.phone_number.to_string()
    } else {
        tracing::warn!("Pesan WhatsApp diabaikan: identitas nomor belum terpetakan");
        return Ok(());
    };
    let payload = payload(&ctx.message, ctx.info.id.as_ref(), &phone);
    messaging::handle_message(
        s,
        json!({"event":"message","device_id":s.config.wa_device,"payload":payload}),
        &Default::default(),
        Some(ctx),
    )
    .await
    .map_err(|e| anyhow::anyhow!(e.1))?;
    Ok(())
}

fn payload(message: &wa::Message, id: &str, phone: &str) -> Value {
    let base = message.get_base_message();
    let context = base.context_info();
    json!({"id":id,"from":format!("{phone}@s.whatsapp.net"),"body":base.text_content().or_else(||base.get_caption()).unwrap_or(""),"is_from_me":false,
        "is_forwarded":context.and_then(|c|c.is_forwarded).unwrap_or(false),
        "forwarding_score":context.and_then(|c|c.forwarding_score).unwrap_or(0),
        "replied_to_id":context.and_then(|c|c.stanza_id.as_deref()).unwrap_or(""),
        "media":media(base).is_some() || context.and_then(|c|c.quoted_message.as_option()).is_some_and(|m|media(m.get_base_message()).is_some())})
}

fn media(message: &wa::Message) -> Option<(&dyn Downloadable, String, String)> {
    if let Some(m) = message.image_message.as_option() {
        Some((
            m,
            "foto.jpg".into(),
            m.mimetype.clone().unwrap_or_else(|| "image/jpeg".into()),
        ))
    } else if let Some(m) = message.document_message.as_option() {
        Some((
            m,
            m.file_name.clone().unwrap_or_else(|| "dokumen".into()),
            m.mimetype
                .clone()
                .unwrap_or_else(|| "application/octet-stream".into()),
        ))
    } else if let Some(m) = message.video_message.as_option() {
        Some((
            m,
            "video.mp4".into(),
            m.mimetype.clone().unwrap_or_else(|| "video/mp4".into()),
        ))
    } else if let Some(m) = message.audio_message.as_option() {
        Some((
            m,
            "audio.ogg".into(),
            m.mimetype.clone().unwrap_or_else(|| "audio/ogg".into()),
        ))
    } else if let Some(m) = message.sticker_message.as_option() {
        Some((
            m,
            "stiker.webp".into(),
            m.mimetype.clone().unwrap_or_else(|| "image/webp".into()),
        ))
    } else {
        None
    }
}

pub(crate) async fn extract_media(ctx: &MessageContext) -> Result<Vec<Upload>> {
    let base = ctx.message.get_base_message();
    let selected = media(base).or_else(|| {
        base.context_info()?
            .quoted_message
            .as_option()
            .and_then(|m| media(m.get_base_message()))
    });
    let Some((downloadable, filename, mime)) = selected else {
        return Ok(vec![]);
    };
    const MAX: u64 = 50 * 1024 * 1024;
    let bytes = tokio::time::timeout(
        Duration::from_secs(60),
        ctx.client
            .download(downloadable, DownloadLimits::new(MAX + 32, MAX)),
    )
    .await??;
    if bytes.is_empty() {
        bail!("Berkas WhatsApp kosong")
    }
    let filename = Path::new(&filename)
        .file_name()
        .and_then(|p| p.to_str())
        .unwrap_or("berkas-whatsapp")
        .to_owned();
    Ok(vec![Upload {
        filename,
        mime,
        bytes,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::{prelude::MessageBuilderExt, protobuf::MessageField};

    #[test]
    fn maps_forwarded_caption_and_quoted_media_to_existing_commands() {
        let mut image = wa::message::ImageMessage::default()
            .with_caption("arsipkan Undangan rapat")
            .with_mimetype("image/png");
        image.context_info = MessageField::some(
            wa::ContextInfo::default()
                .with_is_forwarded(true)
                .with_forwarding_score(2),
        );
        let mut message = wa::Message::default();
        message.image_message = MessageField::some(image);
        let p = payload(&message, "incoming-1", "6281234567890");
        assert_eq!(p["body"], "arsipkan Undangan rapat");
        assert_eq!(p["from"], "6281234567890@s.whatsapp.net");
        assert_eq!(p["is_forwarded"], true);
        assert_eq!(p["forwarding_score"], 2);
        assert_eq!(p["media"], true);

        let mut quote = wa::ContextInfo::default().with_stanza_id("previous-image");
        quote.quoted_message = MessageField::some(message);
        let reply = wa::Message::text_with_context("arsipkan Surat Masuk", quote);
        let p = payload(&reply, "incoming-2", "6281234567890");
        assert_eq!(p["body"], "arsipkan Surat Masuk");
        assert_eq!(p["replied_to_id"], "previous-image");
        assert_eq!(p["media"], true);
        assert!(!crate::messaging::is_forwarded(&p, "arsipkan Surat Masuk"));
        assert!(
            media(
                reply
                    .context_info()
                    .unwrap()
                    .quoted_message
                    .get_base_message()
            )
            .is_some()
        );
    }

    #[tokio::test]
    async fn qr_is_local_and_expires_without_exposing_raw_payload() {
        let wa = WhatsApp::default();
        assert!(wa.qr_svg().await.unwrap().is_none());
        wa.status.lock().await.qr = Some((
            "test-pairing-secret".into(),
            Instant::now(),
            Duration::from_secs(60),
        ));
        let svg = wa.qr_svg().await.unwrap().unwrap();
        assert!(svg.contains("<svg"));
        assert!(!svg.contains("test-pairing-secret"));
        let snapshot = wa.snapshot("native").await;
        assert_eq!(snapshot["qr_available"], true);
        assert!(!snapshot.to_string().contains("test-pairing-secret"));
        wa.status.lock().await.qr.as_mut().unwrap().2 = Duration::ZERO;
        assert!(wa.qr_svg().await.unwrap().is_none());
        assert_eq!(wa.snapshot("native").await["qr_available"], false);
    }

    #[tokio::test]
    async fn sqlite_session_survives_reopen_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.db");
        let bot = Bot::builder()
            .with_backend(SqliteStore::open(path.to_str().unwrap()).await.unwrap())
            .build()
            .await
            .unwrap();
        let client = bot.client();
        let device = client.persistence_manager().get_device_snapshot();
        let key = device.noise_key.public_key.serialize();
        let released = client.store_release();
        let _ = client.shutdown().await;
        drop(device);
        drop(client);
        drop(bot);
        tokio::time::timeout(Duration::from_secs(10), released.wait())
            .await
            .unwrap();
        let reopened = Bot::builder()
            .with_backend(SqliteStore::open(path.to_str().unwrap()).await.unwrap())
            .build()
            .await
            .unwrap();
        assert_eq!(
            reopened
                .client()
                .persistence_manager()
                .get_device_snapshot()
                .noise_key
                .public_key
                .serialize(),
            key
        );
        let _ = reopened.client().shutdown().await;
    }
}
