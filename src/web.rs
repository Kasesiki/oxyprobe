use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{
    ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HeaderName, HeaderValue, SET_COOKIE,
};
use hyper::{Method, Request, Response, StatusCode, Uri};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use url::form_urlencoded;

use crate::model::{RAW_PASSWORD_HEADER, SESSION_COOKIE};
use crate::state::{
    ApiError, AppState, NewChildInput, NewTargetInput, UpdateSettingsInput, UpdateTargetInput,
};

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

const MAX_ADMIN_BODY: usize = 64 * 1024;
const MAX_LOGIN_BODY: usize = 4 * 1024;
const LOGIN_FAILURE_DELAY: Duration = Duration::from_millis(400);

// Scripts stay self-only. Inline styles are allowed because the chart tooltip
// positions itself with a couple of inline style attributes.
const HTML_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub async fn handle(
    req: Request<Incoming>,
    state: Arc<AppState>,
    tls: bool,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let secure = tls || forwarded_https(&req);
    let hsts = if secure {
        let config = state.config.read().await;
        config.hsts.then(|| {
            let mut header = format!("max-age={}", config.hsts_max_age_secs);
            if config.hsts_include_subdomains {
                header.push_str("; includeSubDomains");
            }
            header
        })
    } else {
        None
    };
    let mut response = route(req, state, secure).await;
    add_security_headers(&mut response, hsts.as_deref());
    Ok(response)
}

async fn route(
    req: Request<Incoming>,
    state: Arc<AppState>,
    secure: bool,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    match (method, path.as_str()) {
        (Method::GET, "/") | (Method::GET, "/admin") => index_page(),
        (Method::GET, "/api/history") => match parse_history_query(req.uri()) {
            Ok(query) => {
                let history = state
                    .history_view(query.since, query.limit, query.points)
                    .await;
                json_response(StatusCode::OK, &history)
            }
            Err(err) => api_error(err),
        },
        // `/raw` is a read-only GET export like `/api/history`. When auth is
        // enabled, a valid session cookie or X-Admin-Password header is accepted;
        // secrets are never read from the query string.
        (Method::GET, "/raw") => handle_raw(req, &state).await,
        (Method::POST, "/api/admin/login") => handle_login(req, &state, secure).await,
        (Method::POST, "/api/admin/logout") => handle_logout(req, &state, secure),
        (Method::GET, "/api/admin/state") => match require_session(&req, &state) {
            Ok(()) => {
                let view = state.admin_state().await;
                json_response(StatusCode::OK, &view)
            }
            Err(response) => response,
        },
        (Method::POST, "/api/admin/targets") => handle_add_target(req, &state).await,
        (Method::POST, "/api/admin/targets/update") => handle_update_target(req, &state).await,
        (Method::POST, "/api/admin/targets/delete") => handle_delete_target(req, &state).await,
        (Method::POST, "/api/admin/children") => handle_add_child(req, &state).await,
        (Method::POST, "/api/admin/children/delete") => handle_delete_child(req, &state).await,
        (Method::POST, "/api/admin/settings") => handle_update_settings(req, &state).await,
        (Method::GET, p) if p.starts_with("/static/") => match find_asset(p) {
            Some(asset) => asset_response(asset.bytes, asset.content_type, false),
            None => error_response(StatusCode::NOT_FOUND, "静态资源不存在"),
        },
        _ => {
            if path.starts_with("/static/") {
                return if find_asset(&path).is_some() {
                    method_not_allowed("GET")
                } else {
                    error_response(StatusCode::NOT_FOUND, "静态资源不存在")
                };
            }
            match allowed_method(&path) {
                Some(allow) => method_not_allowed(allow),
                None => error_response(StatusCode::NOT_FOUND, "接口或页面不存在"),
            }
        }
    }
}

fn allowed_method(path: &str) -> Option<&'static str> {
    match path {
        "/" | "/admin" | "/api/history" | "/raw" | "/api/admin/state" => Some("GET"),
        "/api/admin/login"
        | "/api/admin/logout"
        | "/api/admin/targets"
        | "/api/admin/targets/update"
        | "/api/admin/targets/delete"
        | "/api/admin/children"
        | "/api/admin/children/delete"
        | "/api/admin/settings" => Some("POST"),
        _ => None,
    }
}

fn index_page() -> Response<Full<Bytes>> {
    asset_response(EMBEDDED_INDEX_HTML, "text/html; charset=utf-8", true)
}

fn find_asset(path: &str) -> Option<&'static EmbeddedAsset> {
    EMBEDDED_ASSETS.iter().find(|asset| asset.path == path)
}

// ---- raw export -----------------------------------------------------------

#[derive(Debug, Default)]
struct HistoryQuery {
    since: Option<u64>,
    limit: Option<usize>,
    points: Option<usize>,
}

const MAX_HISTORY_POINTS: usize = 10_000;

fn parse_history_query(uri: &Uri) -> Result<HistoryQuery, ApiError> {
    let mut query = HistoryQuery::default();
    for (key, value) in form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        match key.as_ref() {
            "since" => {
                query.since = Some(value.parse::<u64>().map_err(|_| {
                    ApiError::bad_request("查询参数 since 无效（应为 Unix 秒时间戳）")
                })?);
            }
            "limit" => {
                let limit = value
                    .parse::<usize>()
                    .map_err(|_| ApiError::bad_request("查询参数 limit 无效（应为正整数）"))?;
                if limit == 0 {
                    return Err(ApiError::bad_request("查询参数 limit 必须大于 0"));
                }
                query.limit = Some(limit);
            }
            "points" => {
                let points = value.parse::<usize>().map_err(|_| {
                    ApiError::bad_request("查询参数 points 无效（应为 1..=10000 的整数）")
                })?;
                if points == 0 || points > MAX_HISTORY_POINTS {
                    return Err(ApiError::bad_request(
                        "查询参数 points 必须在 1..=10000 之间",
                    ));
                }
                query.points = Some(points);
            }
            _ => {}
        }
    }
    Ok(query)
}

async fn handle_raw(req: Request<Incoming>, state: &AppState) -> Response<Full<Bytes>> {
    let requires_auth = state.config.read().await.raw_requires_auth;
    if requires_auth && !raw_authorized(&req, state).await {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "访问 /raw 需要登录会话 Cookie 或正确的管理密码（请求头 X-Admin-Password）",
        );
    }

    let export = state.raw_export().await;
    json_response(StatusCode::OK, &export)
}

async fn raw_authorized(req: &Request<Incoming>, state: &AppState) -> bool {
    if let Some(token) = session_token(req.headers())
        && state.validate_session(&token)
    {
        return true;
    }
    let supplied = req
        .headers()
        .get(HeaderName::from_static(RAW_PASSWORD_HEADER))
        .and_then(|value| value.to_str().ok());
    match supplied {
        Some(password) if !password.is_empty() => state.verify_admin_password(password).await,
        _ => false,
    }
}

// ---- admin auth -----------------------------------------------------------

#[derive(Deserialize)]
struct LoginRequest {
    password: String,
}

async fn handle_login(
    req: Request<Incoming>,
    state: &AppState,
    secure_cookie: bool,
) -> Response<Full<Bytes>> {
    // Secure is always set on direct TLS, and also when a reverse proxy
    // terminated HTTPS and forwarded X-Forwarded-Proto: https.
    let payload: LoginRequest = match parse_json_request(req, MAX_LOGIN_BODY).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };

    if !state.verify_admin_password(&payload.password).await {
        // Slow down online guessing a little without blocking the async runtime.
        tokio::time::sleep(LOGIN_FAILURE_DELAY).await;
        return error_response(StatusCode::UNAUTHORIZED, "管理密码错误");
    }

    let token = state.create_session();
    let cookie = session_cookie(&token, 86_400, secure_cookie);
    let mut response = json_response(StatusCode::OK, &json!({ "ok": true }));
    match HeaderValue::from_str(&cookie) {
        Ok(value) => {
            response.headers_mut().insert(SET_COOKIE, value);
            response
        }
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "无法创建会话 Cookie"),
    }
}

fn handle_logout(
    req: Request<Incoming>,
    state: &AppState,
    secure_cookie: bool,
) -> Response<Full<Bytes>> {
    if let Some(token) = session_token(req.headers()) {
        state.remove_session(&token);
    }
    let cookie = session_cookie("", 0, secure_cookie);
    let mut response = json_response(StatusCode::OK, &json!({ "ok": true }));
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    response
}

fn session_cookie(token: &str, max_age: u64, secure: bool) -> String {
    let mut cookie =
        format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}");
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn forwarded_https(req: &Request<Incoming>) -> bool {
    req.headers()
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|proto| {
            proto
                .split(',')
                .next()
                .is_some_and(|first| first.trim().eq_ignore_ascii_case("https"))
        })
}

fn require_session(req: &Request<Incoming>, state: &AppState) -> Result<(), Response<Full<Bytes>>> {
    let valid = session_token(req.headers()).is_some_and(|token| state.validate_session(&token));
    if valid {
        Ok(())
    } else {
        Err(error_response(
            StatusCode::UNAUTHORIZED,
            "未登录或会话已过期，请重新登录",
        ))
    }
}

fn session_token(headers: &hyper::HeaderMap) -> Option<String> {
    for value in headers.get_all(COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let pair = pair.trim();
            if let Some(rest) = pair.strip_prefix(SESSION_COOKIE)
                && let Some(token) = rest.strip_prefix('=')
                && !token.is_empty()
            {
                return Some(token.to_owned());
            }
        }
    }
    None
}

// ---- admin mutations ------------------------------------------------------

async fn handle_add_target(req: Request<Incoming>, state: &AppState) -> Response<Full<Bytes>> {
    let payload: NewTargetInput = match parse_admin_json(req, state).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    match state.add_target(payload).await {
        Ok(view) => json_response(StatusCode::CREATED, &view),
        Err(err) => api_error(err),
    }
}

async fn handle_update_target(req: Request<Incoming>, state: &AppState) -> Response<Full<Bytes>> {
    let payload: UpdateTargetInput = match parse_admin_json(req, state).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    match state.update_target(payload).await {
        Ok(view) => json_response(StatusCode::OK, &view),
        Err(err) => api_error(err),
    }
}

#[derive(Deserialize)]
struct IdRequest {
    id: String,
}

async fn handle_delete_target(req: Request<Incoming>, state: &AppState) -> Response<Full<Bytes>> {
    let payload: IdRequest = match parse_admin_json(req, state).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    match state.delete_target(&payload.id).await {
        Ok(()) => json_response(StatusCode::OK, &json!({ "ok": true })),
        Err(err) => api_error(err),
    }
}

async fn handle_add_child(req: Request<Incoming>, state: &AppState) -> Response<Full<Bytes>> {
    let payload: NewChildInput = match parse_admin_json(req, state).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    match state.add_child(payload).await {
        Ok(view) => json_response(StatusCode::CREATED, &view),
        Err(err) => api_error(err),
    }
}

async fn handle_delete_child(req: Request<Incoming>, state: &AppState) -> Response<Full<Bytes>> {
    let payload: IdRequest = match parse_admin_json(req, state).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    match state.delete_child(&payload.id).await {
        Ok(()) => json_response(StatusCode::OK, &json!({ "ok": true })),
        Err(err) => api_error(err),
    }
}

async fn handle_update_settings(req: Request<Incoming>, state: &AppState) -> Response<Full<Bytes>> {
    let payload: UpdateSettingsInput = match parse_admin_json(req, state).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    match state.update_settings(payload).await {
        Ok(()) => {
            let view = state.admin_state().await;
            json_response(StatusCode::OK, &view)
        }
        Err(err) => api_error(err),
    }
}

// ---- request/response helpers --------------------------------------------

async fn parse_admin_json<T: DeserializeOwned>(
    req: Request<Incoming>,
    state: &AppState,
) -> Result<T, Response<Full<Bytes>>> {
    require_session(&req, state)?;
    parse_json_request(req, MAX_ADMIN_BODY).await
}

async fn parse_json_request<T: DeserializeOwned>(
    req: Request<Incoming>,
    max_body: usize,
) -> Result<T, Response<Full<Bytes>>> {
    ensure_json_content_type(&req)?;
    let bytes = read_body_limited(req, max_body).await?;
    serde_json::from_slice::<T>(&bytes)
        .map_err(|err| error_response(StatusCode::BAD_REQUEST, format!("请求 JSON 无效：{err}")))
}

fn ensure_json_content_type(req: &Request<Incoming>) -> Result<(), Response<Full<Bytes>>> {
    let is_json = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if is_json {
        Ok(())
    } else {
        Err(error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "该接口仅接受 Content-Type: application/json",
        ))
    }
}

async fn read_body_limited(
    req: Request<Incoming>,
    max_body: usize,
) -> Result<Bytes, Response<Full<Bytes>>> {
    let (parts, body) = req.into_parts();
    if let Some(length) = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        && length > max_body as u64
    {
        return Err(error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("请求体过大（上限 {max_body} 字节）"),
        ));
    }

    match Limited::new(body, max_body).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err
                .downcast_ref::<http_body_util::LengthLimitError>()
                .is_some()
            {
                Err(error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("请求体过大（上限 {max_body} 字节）"),
                ))
            } else {
                Err(error_response(StatusCode::BAD_REQUEST, "读取请求体失败"))
            }
        }
    }
}

fn api_error(err: ApiError) -> Response<Full<Bytes>> {
    error_response(err.status, err.message)
}

fn asset_response(
    bytes: &'static [u8],
    content_type: &'static str,
    html: bool,
) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from_static(bytes)));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(if html { "no-store" } else { "no-cache" }),
    );
    if html {
        headers.insert(
            HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static(HTML_CSP),
        );
    }
    response
}

fn json_response<T: serde::Serialize>(status: StatusCode, value: &T) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(value)
        .unwrap_or_else(|_| br#"{"error":"response serialization failed"}"#.to_vec());
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(status, &json!({ "error": message.into() }))
}

fn method_not_allowed(allow: &'static str) -> Response<Full<Bytes>> {
    let mut response = error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        format!("该资源仅支持 {allow} 请求"),
    );
    response
        .headers_mut()
        .insert(ALLOW, HeaderValue::from_static(allow));
    response
}

fn add_security_headers(response: &mut Response<Full<Bytes>>, hsts: Option<&str>) {
    let headers = response.headers_mut();
    if let Some(value) = hsts
        && let Ok(value) = HeaderValue::from_str(value)
    {
        headers.insert(HeaderName::from_static("strict-transport-security"), value);
    }
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
}
