//! Private Unix-socket HTTP endpoints behind Tailscale Serve.
// Modified from ndk-vnrit 0.1.29 (Apache-2.0).

use crate::{Args, audio::Audio, telemetry, webrtc::handle_ws};
use anyhow::{Context, Result};
use axum::{
    Router,
    extract::ws::WebSocketUpgrade,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use std::net::Ipv4Addr;
use std::sync::Arc;
/// Shared state passed via axum State to every WebSocket handler.
#[derive(Clone)]
pub(crate) struct ServerState {
    pub(crate) args: Arc<Args>,
    pub(crate) audio: Option<Audio>,
    /// Shared keycode cache (keysym→keycode), built once on first connection.
    pub(crate) keycode_cache:
        Arc<std::sync::OnceLock<std::sync::Arc<std::collections::HashMap<u32, u8>>>>,
}

pub(crate) async fn serve(args: Args) -> Result<()> {
    let state = ServerState {
        args: Arc::new(args),
        audio: Audio::start(),
        keycode_cache: Arc::default(),
    };
    let tailnet_ip = std::env::var("TAILNET_IPV4")
        .unwrap_or_else(|_| "127.0.0.1".into())
        .parse::<Ipv4Addr>()
        .context("invalid TAILNET_IPV4")?;
    let login = std::env::var("VIEWER_LOGIN").context("viewer required")?;
    let origin = std::env::var("VIEWER_ORIGIN").context("origin required")?;
    anyhow::ensure!(
        !login.is_empty() && origin.starts_with("https://"),
        "invalid viewer configuration"
    );
    let app = Router::new()
        .route(
            "/",
            get(move || async move {
                Html(
                    include_str!("../../viewer/index.html")
                        .replace("{{tailnet_ip}}", &tailnet_ip.to_string()),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../../viewer/style.css"),
                )
            }),
        )
        .route(
            "/connection.js",
            get(|| async { javascript(include_str!("../../viewer/connection.js")) }),
        )
        .route(
            "/audio.js",
            get(|| async { javascript(include_str!("../../viewer/audio.js")) }),
        )
        .route(
            "/input.js",
            get(|| async { javascript(include_str!("../../viewer/input.js")) }),
        )
        .route(
            "/telemetry.js",
            get(|| async { javascript(include_str!("../../viewer/telemetry.js")) }),
        )
        .route("/ws", get(ws_handler))
        .route(
            "/metrics",
            axum::routing::post(telemetry::accept)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .with_state(state);
    let protected = app.layer(middleware::from_fn_with_state(
        (login, origin),
        viewer_guard,
    ));
    let listener = tokio::net::UnixListener::bind("viewer.sock")?;
    axum::serve(listener, protected).await?;
    Ok(())
}

fn javascript(source: &'static str) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        source,
    )
}
async fn ws_handler(ws: WebSocketUpgrade, State(state): State<ServerState>) -> impl IntoResponse {
    ws.on_upgrade(move |ws| handle_ws(ws, state))
}

async fn viewer_guard(
    State((login, origin)): State<(String, String)>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let user = req
        .headers()
        .get("tailscale-user-login")
        .and_then(|v| v.to_str().ok());
    let source = req.headers().get("origin").and_then(|v| v.to_str().ok());
    if user != Some(login.as_str())
        || (matches!(req.uri().path(), "/ws" | "/metrics") && source != Some(origin.as_str()))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("x-frame-options", "DENY".parse().unwrap());
    response
        .headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    Ok(response)
}
