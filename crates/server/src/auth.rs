//! Logging in with Supabase Auth. The browser signs in with Supabase (email link or an OAuth provider) and sends the
//! access token here once; the server asks Supabase who it belongs to and hands back the account's own Bracket
//! token, which every other request keeps using. So the rest of the API doesn't change, and nothing here has to
//! verify JWT signatures.

use std::time::Duration;

use serde_json::Value;

use crate::app::App;
use crate::error::{ApiResult, http};

pub struct AuthUser {
    pub id: String,
    pub email: Option<String>,
}

pub async fn verify(app: &App, access_token: &str) -> ApiResult<AuthUser> {
    let (Some(url), Some(key)) = (&app.cfg.supabase_url, &app.cfg.supabase_anon_key) else {
        return Err(http(404, "Logging in isn't set up on this server."));
    };
    let res = app
        .http
        .get(format!("{url}/auth/v1/user"))
        .header("apikey", key)
        .bearer_auth(access_token)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| http(502, format!("Couldn't reach the login service: {e}")))?;
    if res.status() == 401 || res.status() == 403 {
        return Err(http(401, "That login has expired. Log in again."));
    }
    if !res.status().is_success() {
        return Err(http(502, format!("The login service answered HTTP {}.", res.status().as_u16())));
    }
    let v: Value = res.json().await.map_err(|_| http(502, "The login service sent an unreadable answer."))?;
    let id = v["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| http(502, "The login service sent no user."))?;
    Ok(AuthUser { id: id.to_string(), email: v["email"].as_str().filter(|e| !e.is_empty()).map(str::to_string) })
}
