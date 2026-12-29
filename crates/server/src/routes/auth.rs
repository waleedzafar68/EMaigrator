//! The first admin, invites, sign-in and password resets.

use std::{
    io::{Write, stderr},
    net::SocketAddr,
    sync::Arc,
};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
};
use axum_extra::extract::cookie::CookieJar;
use emaigrator_core::Account;
use emaigrator_engine::{
    LoginError, Mail, NO_ANSWER, StoreError, User, password_problem, sql_state,
};
use ipnet::IpNet;
use secrecy::{ExposeSecret, SecretString};
use time::{Duration, OffsetDateTime};
use tokio::time::timeout;
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, ApiJson, Code},
    router::ANSWER_TIME,
    session::{self, Admin, SignedIn, client_address},
    wire::{
        ApiErrorBody, InviteRequest, InviteResponse, LoginRequest, Me, RegisterRequest,
        ResetConfirm, ResetRequest,
    },
};

impl From<User> for Me {
    fn from(user: User) -> Self {
        Self {
            id: user.id,
            tenant_id: user.tenant.get(),
            email: user.email.as_str().to_owned(),
            is_admin: user.is_admin,
        }
    }
}

impl From<LoginError> for ApiError {
    fn from(error: LoginError) -> Self {
        match error {
            LoginError::Wrong => Self::new(Code::InvalidCredentials),
            LoginError::Limited { retry_after } => Self {
                retry_after: Some(retry_after),
                ..Self::new(Code::RateLimited)
            },
        }
    }
}

fn email(text: &str) -> Result<Account, ApiError> {
    Account::parse(text).map_err(|_| {
        ApiError::field(
            "email",
            "Enter an email address, for example name@example.com.",
        )
    })
}

/// The first admin with the setup code, everybody else with an invite code.
#[utoipa::path(post, path = "/api/v1/auth/register", request_body = RegisterRequest, responses(
    (status = 201, body = Me), (status = 400, body = ApiErrorBody), (status = 403, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn register(
    State(app): State<AppState>,
    ApiJson(body): ApiJson<RegisterRequest>,
) -> Result<(StatusCode, CookieJar, Json<Me>), ApiError> {
    let email = email(&body.email)?;
    let organization = body.organization_name.as_deref().map(str::trim);
    if organization
        .is_some_and(|name| name.chars().count() > 256 || name.contains(char::is_control))
    {
        let text = "Use at most 256 characters, without line breaks.";
        return Err(ApiError::field("organizationName", text));
    }
    let made = app
        .store
        .register(&body.code, &email, &body.password, organization);
    let (user, token) = made.await.map_err(|error| match error {
        StoreError::NotFound => ApiError::new(Code::RegistrationClosed),
        StoreError::NotReady("VALIDATION_FAILED") => match password_problem(&body.password) {
            Some(text) => ApiError::field("password", text),
            None => ApiError::field("email", "This invite is for another email address."),
        },
        error => error.into(),
    })?;
    let cookie = session::open(&app.settings, &token);
    Ok((StatusCode::CREATED, cookie, Json(user.into())))
}

#[utoipa::path(post, path = "/api/v1/auth/login", request_body = LoginRequest, responses(
    (status = 200, body = Me), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 429, body = ApiErrorBody),
))]
pub(crate) async fn login(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Extension(trusted): Extension<Arc<[IpNet]>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<LoginRequest>,
) -> Result<(CookieJar, Json<Me>), ApiError> {
    let email = email(&body.email)?;
    let address = client_address(peer.ip(), &headers, &trusted);
    let token = app.store.login(&email, &body.password, address).await??;
    // `None`: a reset has just ended it.
    let user = app.store.session(&token).await?.ok_or(LoginError::Wrong)?;
    Ok((session::open(&app.settings, &token), Json(user.into())))
}

/// Works without a session too: the browser forgets its cookie.
#[utoipa::path(post, path = "/api/v1/auth/logout", responses((status = 204)))]
pub(crate) async fn logout(
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Result<(StatusCode, CookieJar), ApiError> {
    if let Some(token) = session::token(&app.settings, &headers) {
        app.store.logout(&token).await?;
    }
    Ok((StatusCode::NO_CONTENT, session::close(&app.settings)))
}

#[utoipa::path(get, path = "/api/v1/auth/me", responses(
    (status = 200, body = Me), (status = 401, body = ApiErrorBody),
))]
pub(crate) async fn me(SignedIn { user, .. }: SignedIn) -> Json<Me> {
    Json(user.into())
}

/// A link for one more person of the same tenant. For admins.
#[utoipa::path(post, path = "/api/v1/auth/invites", request_body = InviteRequest, responses(
    (status = 201, body = InviteResponse), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 403, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn invite(
    Admin(user): Admin,
    State(app): State<AppState>,
    ApiJson(body): ApiJson<InviteRequest>,
) -> Result<(StatusCode, Json<InviteResponse>), ApiError> {
    let code = app.store.invite(&user, &email(&body.email)?).await?;
    let (url, code) = (&app.settings.public_url, code.expose_secret());
    let made = InviteResponse {
        link: format!("{url}/register#invite={code}"),
        expires_at: OffsetDateTime::now_utc() + Duration::days(7),
    };
    Ok((StatusCode::CREATED, Json(made)))
}

/// The same answer for every email address, before anybody looks for the account.
#[utoipa::path(post, path = "/api/v1/auth/reset-request", request_body = ResetRequest, responses(
    (status = 202), (status = 400, body = ApiErrorBody), (status = 429, body = ApiErrorBody),
))]
pub(crate) async fn reset_request(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Extension(trusted): Extension<Arc<[IpNet]>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ResetRequest>,
) -> Result<StatusCode, ApiError> {
    let address = client_address(peer.ip(), &headers, &trusted);
    app.store.count_address(address).await??;
    let email = email(&body.email)?;
    tokio::spawn(async move {
        match timeout(ANSWER_TIME, app.store.request_reset(&email)).await {
            Ok(Ok(Some((stored, code)))) => give_out(&app, stored, &code).await,
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                tracing::error!(code = sql_state(&error), "no reset link: {error}");
            }
            Err(_) => tracing::error!("no reset link: the work took longer than {ANSWER_TIME:?}"),
        }
    });
    Ok(StatusCode::ACCEPTED)
}

/// By mail, once. A program that stops meanwhile sends none, and the person asks again. Without a mailer the link
/// is for the person who runs the server: on standard error and never in a span, so no trace export has it. Whoever
/// collects the output of the container gets it too.
async fn give_out(app: &AppState, to: Account, code: &SecretString) {
    let (url, secret) = (&app.settings.public_url, code.expose_secret());
    let link = format!("{url}/reset#code={secret}");
    let Some(mailer) = &app.mailer else {
        // Nobody is left to tell when it cannot be written.
        let _ = writeln!(stderr(), "Reset link: {link}");
        return;
    };
    let mail = Mail {
        id: Uuid::now_v7().to_string(),
        to,
        subject: "Reset your EMaigrator password".to_owned(),
        text: format!(
            "Open this link within one hour to choose a new password:\n\n{link}\n\n\
             If you did not ask for it, ignore this mail. Your password stays as it is.\n"
        ),
    };
    if let Err(error) = mailer.send(mail).await {
        // Without an answer it may have arrived, and its link must work.
        if error.code.as_str() != NO_ANSWER {
            let forgotten = timeout(ANSWER_TIME, app.store.forget_reset(code)).await;
            if !matches!(forgotten, Ok(Ok(()))) {
                tracing::warn!("the code of a mail that was not sent counts until it ends");
            }
        }
        tracing::error!(code = %error.code, "no reset link: the mail was not sent");
    }
}

/// Ends every session of the user.
#[utoipa::path(post, path = "/api/v1/auth/reset", request_body = ResetConfirm, responses(
    (status = 204), (status = 400, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
))]
pub(crate) async fn reset(
    State(app): State<AppState>,
    ApiJson(body): ApiJson<ResetConfirm>,
) -> Result<StatusCode, ApiError> {
    let done = app.store.reset_password(&body.code, &body.password).await;
    done.map_err(|error| match (&error, password_problem(&body.password)) {
        (StoreError::NotReady("VALIDATION_FAILED"), Some(text)) => {
            ApiError::field("password", text)
        }
        (StoreError::NotFound, _) => ApiError {
            message: "This link was used already, or it is too old. Ask for a new one.".to_owned(),
            ..ApiError::new(Code::NotFound)
        },
        _ => error.into(),
    })?;
    Ok(StatusCode::NO_CONTENT)
}
