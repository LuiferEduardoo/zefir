//! Dashboard authentication: the session cookie, the CSRF and `Origin` checks,
//! and the `/auth/*` endpoints (status, setup, login, logout, session, sessions).
//! Payloads are documented in `docs/api.md`.

use std::net::{IpAddr, SocketAddr};

use axum::extract::connect_info::ConnectInfo;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use zefir_domain::{Actor, SecretValue, SessionId, Timestamp, User};

use super::{ApiError, ApiResult, AppState};
use crate::app::{
    AppError, AuditEvent, AuthOptions, ClientInfo, Principal, SessionGrant, anonymous,
};

/// Cookie name when `auth.cookie_secure` is on: the `__Host-` prefix makes
/// browsers require `Secure`, `Path=/` and no `Domain`.
pub const SECURE_COOKIE: &str = "__Host-zefir_session";
/// Cookie name when `auth.cookie_secure` is off (plain-HTTP development).
pub const PLAIN_COOKIE: &str = "zefir_session";
/// Header carrying the session's CSRF token on unsafe requests.
pub const CSRF_HEADER: &str = "x-csrf-token";

fn cookie_name(options: &AuthOptions) -> &'static str {
    if options.cookie_secure {
        SECURE_COOKIE
    } else {
        PLAIN_COOKIE
    }
}

/// The session cookie value sent by the client, if any.
pub(super) fn session_cookie<'a>(headers: &'a HeaderMap, options: &AuthOptions) -> Option<&'a str> {
    let name = cookie_name(options);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

/// `Set-Cookie` for a session (`value`), or one that clears it (`None`).
fn set_cookie(options: &AuthOptions, value: Option<&str>) -> Result<HeaderValue, AppError> {
    let max_age = match value {
        Some(_) => options.session_ttl.as_secs(),
        None => 0,
    };
    let secure = if options.cookie_secure {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}",
        cookie_name(options),
        value.unwrap_or_default(),
    ))
    .map_err(|e| AppError::Internal(e.to_string()))
}

/// `true` if the request has no `Origin` header, or one matching the server's
/// own origin: `auth.public_url` when configured, the `Host` header otherwise.
pub(super) fn origin_allowed(headers: &HeaderMap, options: &AuthOptions) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    if let Some(expected) = &options.public_origin {
        return origin.eq_ignore_ascii_case(expected);
    }
    let authority = origin.split_once("://").map(|(_, rest)| rest);
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    matches!((authority, host), (Some(a), Some(h)) if a.eq_ignore_ascii_case(h))
}

/// The CSRF check of a cookie-authenticated unsafe request: the
/// `X-CSRF-Token` header must equal the session's token and the `Origin`, if
/// sent, must be the server's.
pub(super) fn check_csrf(
    headers: &HeaderMap,
    expected: &str,
    options: &AuthOptions,
) -> Result<(), AppError> {
    let token_ok = headers
        .get(CSRF_HEADER)
        .is_some_and(|sent| bool::from(sent.as_bytes().ct_eq(expected.as_bytes())));
    if token_ok && origin_allowed(headers, options) {
        Ok(())
    } else {
        Err(AppError::Forbidden("csrf check failed".to_owned()))
    }
}

/// The client address the reverse proxy reported (the last `X-Forwarded-For`
/// entry), set by the proxy-only listener only
/// ([`crate::server::serve_proxy`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardedClient(pub IpAddr);

/// The client of a request: its address and `User-Agent`. The address is the
/// [`ForwardedClient`] on the proxy listener, the TCP peer otherwise (when the
/// server provides it).
#[derive(Debug, Clone)]
pub struct Client(pub ClientInfo);

impl Client {
    /// Reads the client from request parts.
    #[must_use]
    pub fn from_parts(parts: &Parts) -> Self {
        let forwarded = parts
            .extensions
            .get::<ForwardedClient>()
            .map(|ForwardedClient(ip)| *ip);
        let peer = || {
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(addr)| addr.ip())
        };
        Self(ClientInfo {
            ip: forwarded.or_else(peer).map(|ip| ip.to_string()),
            user_agent: parts
                .headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
        })
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Client {
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        std::future::ready(Ok(Self::from_parts(parts)))
    }
}

// --- JSON shapes ---------------------------------------------------------------

fn user_json(user: &User) -> Value {
    json!({
        "id": user.id.to_string(),
        "username": user.username.as_str(),
        "role": user.role.as_str(),
        "created_at": user.created_at.as_millis(),
    })
}

/// The current principal (`GET /auth/session`, login and setup responses).
#[must_use]
pub fn principal_json(principal: &Principal) -> Value {
    let scopes: Vec<&str> = principal.scopes().iter().map(|s| s.as_str()).collect();
    match principal {
        Principal::Session { user, session } => json!({
            "kind": "user",
            "user": user_json(user),
            "token": null,
            "scopes": scopes,
            "csrf_token": session.csrf_token,
            "expires_at": session.expires_at.as_millis(),
        }),
        Principal::Token(token) => json!({
            "kind": "token",
            "user": null,
            "token": { "id": token.id.to_string(), "name": token.name },
            "scopes": scopes,
            "csrf_token": null,
            "expires_at": token.expires_at.map(Timestamp::as_millis),
        }),
    }
}

// --- Handlers ------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetupBody {
    setup_token: String,
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LoginBody {
    username: String,
    password: String,
}

fn require_origin(headers: &HeaderMap, options: &AuthOptions) -> Result<(), AppError> {
    if origin_allowed(headers, options) {
        Ok(())
    } else {
        Err(AppError::Forbidden("csrf check failed".to_owned()))
    }
}

fn granted(status: StatusCode, options: &AuthOptions, grant: SessionGrant) -> ApiResult<Response> {
    let cookie = set_cookie(options, Some(&grant.cookie))?;
    let principal = Principal::Session {
        user: grant.user,
        session: grant.session,
    };
    let mut response = (status, Json(principal_json(&principal))).into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(response)
}

/// `GET /auth/status`.
pub(super) async fn status(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(
        json!({ "setup_required": app.setup_required().await? }),
    ))
}

/// `POST /auth/setup`.
pub(super) async fn setup(
    State(app): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(body): Json<SetupBody>,
) -> ApiResult<Response> {
    let options = app.auth_options().clone();
    require_origin(&headers, &options)?;
    let ip = client.ip.clone();
    let result = app
        .setup(
            &body.setup_token,
            &body.username,
            SecretValue::new(body.password),
            client,
        )
        .await;
    let actor = match &result {
        Ok(grant) => principal_of(grant).actor(),
        Err(_) => anonymous(Some(&body.username)),
    };
    record_auth(&app, actor, "auth.setup", "/api/v1/auth/setup", ip, &result).await;
    granted(StatusCode::CREATED, &options, result?)
}

/// `POST /auth/login`.
pub(super) async fn login(
    State(app): State<AppState>,
    Client(client): Client,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> ApiResult<Response> {
    let options = app.auth_options().clone();
    require_origin(&headers, &options)?;
    let ip = client.ip.clone();
    let result = app
        .login(&body.username, SecretValue::new(body.password), client)
        .await;
    let (actor, action) = match &result {
        Ok(grant) => (principal_of(grant).actor(), "auth.login"),
        Err(_) => (anonymous(Some(&body.username)), "auth.login_failed"),
    };
    record_auth(&app, actor, action, "/api/v1/auth/login", ip, &result).await;
    granted(StatusCode::OK, &options, result?)
}

fn principal_of(grant: &SessionGrant) -> Principal {
    Principal::Session {
        user: grant.user.clone(),
        session: grant.session.clone(),
    }
}

/// Records a login or setup attempt with its outcome (never the password).
async fn record_auth(
    app: &AppState,
    actor: Actor,
    action: &str,
    target: &str,
    ip: Option<String>,
    result: &Result<SessionGrant, AppError>,
) {
    let status = match result {
        Ok(_) if action == "auth.setup" => StatusCode::CREATED,
        Ok(_) => StatusCode::OK,
        Err(err) => ApiError::status_of(err),
    };
    app.record(AuditEvent {
        actor,
        action: action.to_owned(),
        target: target.to_owned(),
        ip,
        status: Some(status.as_u16()),
        details: json!({}),
    })
    .await;
}

/// `POST /auth/logout`.
pub(super) async fn logout(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Response> {
    let (_, session) = principal.session()?;
    app.logout(session.id).await?;
    let cookie = set_cookie(app.auth_options(), None)?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(response)
}

/// `GET /auth/session`.
pub(super) async fn session(Extension(principal): Extension<Principal>) -> Json<Value> {
    Json(principal_json(&principal))
}

/// `GET /auth/sessions`.
pub(super) async fn sessions(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Vec<Value>>> {
    let (user, current) = principal.session()?;
    let sessions = app.sessions_of(user.id).await?;
    Ok(Json(
        sessions
            .iter()
            .map(|s| {
                json!({
                    "id": s.id.to_string(),
                    "created_at": s.created_at.as_millis(),
                    "last_seen_at": s.last_seen_at.as_millis(),
                    "expires_at": s.expires_at.as_millis(),
                    "ip": s.ip,
                    "user_agent": s.user_agent,
                    "current": s.id == current.id,
                })
            })
            .collect(),
    ))
}

/// `DELETE /auth/sessions/{id}`.
pub(super) async fn revoke_session(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let (user, _) = principal.session()?;
    let id: SessionId = id
        .parse()
        .map_err(|e: zefir_domain::ValidationError| ApiError(e.into()))?;
    app.revoke_session(user.id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
