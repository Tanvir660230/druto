//! Local server the browser extension talks to. It listens on 127.0.0.1 only and
//! answers browser extensions alone, so web pages cannot add downloads.

use crate::manager::{AddReq, Manager};
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tauri::Emitter;

/// Ports tried in turn when the usual one is taken by another program.
pub const PORTS: u16 = 10;

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AddBody {
    pub url: String,
    pub file_name: Option<String>,
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub size: Option<u64>,
    pub mime: Option<String>,
    /// "media" when the extension sends a video page rather than a file.
    pub kind: Option<String>,
    /// The browser already started this download: check Druto can fetch the
    /// link itself before the browser's copy is cancelled.
    #[serde(default)]
    pub check: bool,
}

pub async fn serve(m: Arc<Manager>, port: u16) {
    let app = Router::new()
        .route("/ping", get(ping).options(preflight))
        .route("/add", post(add).options(preflight))
        .with_state(m.clone());
    for p in port..port.saturating_add(PORTS) {
        match tokio::net::TcpListener::bind(("127.0.0.1", p)).await {
            Ok(listener) => {
                m.port.store(p as u32, Ordering::SeqCst);
                crate::log_info!("browser bridge on 127.0.0.1:{p}");
                let _ = axum::serve(listener, app).await;
                return;
            }
            Err(e) => crate::log_warn!("browser bridge could not use port {p}: {e}"),
        }
    }
}

/// The origin to answer, if the caller is a browser extension.
fn allowed(h: &HeaderMap) -> Option<String> {
    match h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(o) => {
            let ext = ["chrome-extension://", "moz-extension://", "extension://", "safari-web-extension://"];
            ext.iter().any(|p| o.starts_with(p)).then(|| o.to_string())
        }
        // No Origin: only accept with our own header, which a web page cannot send without a preflight.
        None => h.contains_key("x-druto").then(|| "*".to_string()),
    }
}

fn with_cors(origin: &str, mut r: Response) -> Response {
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(origin) {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
    }
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("content-type, x-druto"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, OPTIONS"));
    r
}

async fn preflight(h: HeaderMap) -> Response {
    match allowed(&h) {
        Some(o) => with_cors(&o, StatusCode::NO_CONTENT.into_response()),
        None => StatusCode::FORBIDDEN.into_response(),
    }
}

/// Notes which browser the extension runs in, so the window can show it as connected.
fn note_browser(m: &Manager, h: &HeaderMap) {
    let ua = h.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let b = crate::browsers::from_user_agent(ua);
    if m.browsers.record(b, chrono::Utc::now().timestamp_millis()) {
        crate::log_info!("browser extension connected: {b}");
        let _ = m.app.emit("browsers-changed", ());
    }
}

async fn ping(State(m): State<Arc<Manager>>, h: HeaderMap) -> Response {
    let Some(o) = allowed(&h) else { return StatusCode::FORBIDDEN.into_response() };
    note_browser(&m, &h);
    let intercept = m.st.lock().settings.intercept;
    let body = serde_json::json!({
        "app": "Druto",
        "version": env!("CARGO_PKG_VERSION"),
        "intercept": intercept,
        "port": m.port.load(Ordering::SeqCst),
    });
    with_cors(&o, Json(body).into_response())
}

/// Can Druto fetch this link itself, the way the browser did? A download the
/// browser got from a form (POST) or behind a one-time token answers Druto with
/// an error or a web page instead of the file: then the browser keeps it.
async fn fetchable(m: &Manager, b: &AddBody) -> Result<(), String> {
    let headers = crate::engine::build_headers(&crate::engine::ReqInfo {
        referer: b.referer.clone(),
        cookies: b.cookies.clone(),
        user_agent: b.user_agent.clone(),
    });
    let p = tokio::time::timeout(Duration::from_secs(12), crate::engine::probe(&m.client, &b.url, &headers))
        .await
        .map_err(|_| "the server did not answer in time".to_string())??;
    let got_page = p.mime.as_deref().is_some_and(|x| x.starts_with("text/html"));
    let wanted_page = b.mime.as_deref().is_some_and(|x| x.starts_with("text/html"));
    if got_page && !wanted_page {
        return Err("the link answers Druto with a web page, not the file".into());
    }
    if let (Some(a), Some(want)) = (p.size, b.size) {
        if want > 0 && a != want {
            return Err(format!("the link gives Druto {a} bytes, the browser {want}"));
        }
    }
    Ok(())
}

async fn add(State(m): State<Arc<Manager>>, h: HeaderMap, Json(b): Json<AddBody>) -> Response {
    let Some(o) = allowed(&h) else { return StatusCode::FORBIDDEN.into_response() };
    note_browser(&m, &h);
    let plain_file = !matches!(b.kind.as_deref(), Some("media" | "torrent"))
        && !crate::model::is_torrent_source(&b.url)
        && b.mime.as_deref() != Some("application/x-bittorrent");
    if b.check && plain_file && b.url.starts_with("http") {
        if let Err(e) = fetchable(&m, &b).await {
            crate::log_info!("left to the browser: {} ({e})", crate::logx::site(&b.url));
            let r = (StatusCode::CONFLICT, Json(serde_json::json!({ "ok": false, "fallback": true, "error": e }))).into_response();
            return with_cors(&o, r);
        }
    }
    let ask = m.st.lock().settings.ask_before;
    crate::log_info!("from the browser: {} (ask first: {ask})", crate::logx::site(&b.url));
    let result = if ask {
        // Queued here, so nothing is lost while the window is closed or busy with another one.
        m.requests.lock().push_back(b);
        crate::window::show(&m.app);
        let _ = m.app.emit("add-request", ());
        Ok(())
    } else {
        m.add(AddReq {
            url: b.url,
            file_name: b.file_name,
            start: true,
            referer: b.referer,
            cookies: b.cookies,
            user_agent: b.user_agent,
            kind: b.kind,
            mime: b.mime,
            ..Default::default()
        })
        .map(|_| ())
    };
    let r = match result {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
    };
    with_cors(&o, r)
}
