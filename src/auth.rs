use crate::{
    AppState, db,
    web::{Error, ResponseResult},
};
use axum::{
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

pub const COOKIE: &str = "simetri_session";
pub const STATE_COOKIE: &str = "simetri_oauth_state";
#[derive(Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub email: String,
    pub exp: i64,
    pub iat: i64,
}
pub fn token(secret: &str, sub: &str, email: &str, seconds: i64) -> anyhow::Result<String> {
    let now = chrono::Utc::now().timestamp();
    Ok(encode(
        &Header::default(),
        &Claims {
            sub: sub.into(),
            email: email.into(),
            exp: now + seconds,
            iat: now,
        },
        &EncodingKey::from_secret(secret.as_bytes()),
    )?)
}
pub fn verify(secret: &str, token: &str) -> Option<Claims> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = 0;
    decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .ok()
    .map(|d| d.claims)
}
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|s| s.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|s| s.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, v)| v)
}
pub fn set_cookie(state: &AppState, response: &mut Response, name: &str, value: &str, age: i64) {
    let s = format!(
        "{name}={value}; Path={}; Max-Age={age}; HttpOnly; SameSite=Lax{}",
        state.config.cookie_path(),
        if state.config.secure { "; Secure" } else { "" }
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, s.parse().expect("validated cookie"));
}
pub async fn current_user(state: &AppState, headers: &HeaderMap) -> anyhow::Result<Option<Value>> {
    let Some(claims) = cookie(headers, COOKIE).and_then(|t| verify(&state.config.secret, t)) else {
        return Ok(None);
    };
    let Ok(uid) = claims.sub.parse::<i64>() else {
        return Ok(None);
    };
    let users=db::rows(&state.pool,"SELECT u.*,to_jsonb(o) AS opd FROM users u LEFT JOIN ta_opd o ON o.id_sub_pd=u.opd_id WHERE u.id=($1->>'id')::integer AND u.is_active=true",json!({"id":uid})).await?;
    Ok(users.into_iter().next().map(db::decorate))
}
pub async fn handle(
    state: &AppState,
    path: &str,
    query: &Value,
    headers: &HeaderMap,
) -> ResponseResult {
    if path == "/logout" {
        let mut response = crate::web::redirect(&state.config.url("/login"));
        set_cookie(state, &mut response, COOKIE, "", 0);
        if !state.config.root_path.is_empty() {
            response.headers_mut().append(
                header::SET_COOKIE,
                format!(
                    "{COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax{}",
                    if state.config.secure { "; Secure" } else { "" }
                )
                .parse()
                .unwrap(),
            );
        }
        return Ok(response);
    }
    if query.get("code").is_some()
        || query.get("state").is_some()
        || query.get("error").is_some()
        || path == "/oauthcallback"
    {
        let nonce = db::text(query, "state");
        let cookie_nonce = cookie(headers, STATE_COOKIE).unwrap_or("");
        let secret = format!("{}:oauth", state.config.secret);
        let valid = !nonce.is_empty()
            && nonce.as_bytes().ct_eq(cookie_nonce.as_bytes()).into()
            && verify(&secret, nonce).is_some();
        let mut response = if !valid {
            crate::web::redirect(&state.config.url("/login?error=invalid_state"))
        } else if db::text(query, "code").is_empty() || query.get("error").is_some() {
            crate::web::redirect(&state.config.url("/login?error=no_code"))
        } else {
            match finish(state, db::text(query, "code"), headers).await {
                Ok(response) => response,
                Err(e) => {
                    tracing::warn!(error=%e,"OAuth gagal");
                    crate::web::redirect(&state.config.url("/login?error=oauth_failed"))
                }
            }
        };
        set_cookie(state, &mut response, STATE_COOKIE, "", 0);
        return Ok(response);
    }
    if state.config.google_id.is_empty() || state.config.google_secret.is_empty() {
        return Err(Error::bad("Google OAuth belum dikonfigurasi"));
    }
    let mut random = [0u8; 32];
    OsRng.fill_bytes(&mut random);
    let nonce = token(
        &format!("{}:oauth", state.config.secret),
        &random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        "oauth",
        600,
    )?;
    let mut url = reqwest::Url::parse(&state.services.oauth_authorize).unwrap();
    url.query_pairs_mut().extend_pairs([
        ("client_id", state.config.google_id.as_str()),
        ("redirect_uri", &state.config.google_redirect),
        ("response_type", "code"),
        ("scope", "openid email profile"),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("state", &nonce),
    ]);
    let mut response = crate::web::redirect(url.as_str());
    set_cookie(state, &mut response, STATE_COOKIE, &nonce, 600);
    Ok(response)
}
async fn finish(state: &AppState, code: &str, headers: &HeaderMap) -> anyhow::Result<Response> {
    let tokens: Value = state
        .http
        .post(&state.services.oauth_token)
        .form(&[
            ("code", code),
            ("client_id", &state.config.google_id),
            ("client_secret", &state.config.google_secret),
            ("redirect_uri", &state.config.google_redirect),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let access = tokens["access_token"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Google tidak mengembalikan token"))?;
    let info: Value = state
        .http
        .get(&state.services.oauth_userinfo)
        .bearer_auth(access)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    if info["verified_email"] != true {
        anyhow::bail!("Email belum diverifikasi");
    }
    let email = db::text(&info, "email").to_lowercase();
    let users = db::rows(
        &state.pool,
        "SELECT * FROM users WHERE lower(email)=$1->>'email'",
        json!({"email":email}),
    )
    .await?;
    let Some(mut user) = users.into_iter().next() else {
        return Ok(crate::web::redirect(
            &state.config.url("/login?error=not_registered"),
        ));
    };
    if user["is_active"] != true {
        return Ok(crate::web::redirect(
            &state.config.url("/login?error=inactive"),
        ));
    }
    if !db::text(&info, "name").is_empty() {
        user["name"] = info["name"].clone();
    }
    if !db::text(&info, "picture").is_empty() {
        user["avatar"] = info["picture"].clone();
    }
    user["updated_at"] = json!(db::now());
    let mut tx = state.pool.begin().await?;
    db::save_tx(&mut tx, "users", &user).await?;
    db::audit_tx(
        &mut tx,
        &user,
        "LOGIN",
        "auth",
        db::id(&user),
        "Masuk via Google OAuth",
        headers,
    )
    .await?;
    tx.commit().await?;
    let mut response = crate::web::redirect(&state.config.url("/kronologi"));
    set_cookie(
        state,
        &mut response,
        COOKIE,
        &token(
            &state.config.secret,
            &db::id(&user).to_string(),
            &email,
            604800,
        )?,
        604800,
    );
    Ok(response.into_response())
}
