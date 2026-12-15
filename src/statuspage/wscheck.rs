//! Web Panel live-updates self-check: open a WebSocket to Lynx's own public address, the same path
//! the panel uses (`wss://<PUBLIC_URL host>/backend/ws`, see `web/src/lib/live.ts` and `nginx.conf`),
//! send an `auth` message with a session that cannot exist, and wait for the server's answer. A
//! refusal with the panel's close code (4401) is the expected outcome: it proves the path through the
//! domain, any reverse proxy in front, nginx and the backend works. A failed handshake, a closed
//! connection without a close frame or no answer in time is a failure.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use ws_client::tungstenite::Message;

/// The whole check gives up after this.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Session sent by the check (never a valid one: real sessions are 64 hex characters).
const PROBE_SESSION: &str = "lynx-status-check";
/// Header marking the check's request, so the panel's usage stats do not count it.
pub const PROBE_HEADER: &str = "x-lynx-self-check";

/// `wss://host[:port][/prefix]/backend/ws` for an `https://` (or `ws://` for an `http://`) public URL.
pub fn socket_url(public_url: &str) -> Option<String> {
    let u = url::Url::parse(public_url.trim()).ok()?;
    let scheme = match u.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return None,
    };
    let host = u.host_str()?;
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    let prefix = u.path().trim_end_matches('/');
    Some(format!("{scheme}://{host}{port}{prefix}/backend/ws"))
}

/// True when the server answered over the socket (a 4xxx close code or any message).
pub async fn check(url: &str, timeout: Duration) -> bool {
    let run = async {
        use ws_client::tungstenite::client::IntoClientRequest;
        let mut req = url.into_client_request().ok()?;
        req.headers_mut().insert(PROBE_HEADER, ws_client::tungstenite::http::HeaderValue::from_static("1"));
        let (mut ws, _) = ws_client::connect_async(req).await.ok()?;
        let hello = format!(r#"{{"type":"auth","session":"{PROBE_SESSION}"}}"#);
        ws.send(Message::Text(hello.into())).await.ok()?;
        let answered = match ws.next().await {
            Some(Ok(Message::Close(Some(frame)))) => (4000..5000).contains(&u16::from(frame.code)),
            Some(Ok(Message::Close(None))) => false,
            Some(Ok(_)) => true,
            _ => false,
        };
        let _ = ws.close(None).await;
        Some(answered)
    };
    matches!(tokio::time::timeout(timeout, run).await, Ok(Some(true)))
}

#[cfg(test)]
mod tests {
    use axum::{
        extract::{
            ws::{CloseFrame, Message as AxMessage, WebSocket},
            WebSocketUpgrade,
        },
        routing::get,
        Router,
    };

    use super::*;

    #[test]
    fn socket_urls() {
        assert_eq!(socket_url("https://lynx.example.com").as_deref(), Some("wss://lynx.example.com/backend/ws"));
        assert_eq!(socket_url("https://lynx.example.com/").as_deref(), Some("wss://lynx.example.com/backend/ws"));
        assert_eq!(socket_url("http://10.0.0.2:8080").as_deref(), Some("ws://10.0.0.2:8080/backend/ws"));
        assert_eq!(socket_url("https://x.example/app/").as_deref(), Some("wss://x.example/app/backend/ws"));
        assert_eq!(socket_url(""), None);
        assert_eq!(socket_url("ftp://x"), None);
    }

    async fn refuse(mut socket: WebSocket) {
        let _ = socket.recv().await;
        let _ = socket
            .send(AxMessage::Close(Some(CloseFrame {
                code: 4401,
                reason: "unauthorized".into(),
            })))
            .await;
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn refused_session_means_the_path_works() {
        let base = serve(Router::new().route(
            "/backend/ws",
            get(|ws: WebSocketUpgrade| async move { ws.on_upgrade(refuse) }),
        ))
        .await;
        let url = socket_url(&base).unwrap();
        assert!(check(&url, TIMEOUT).await);
    }

    #[tokio::test]
    async fn no_upgrade_or_no_answer_fails() {
        // A plain page where the socket should be (proxy without WebSocket support).
        let base = serve(Router::new().route("/backend/ws", get(|| async { "hello" }))).await;
        assert!(!check(&socket_url(&base).unwrap(), TIMEOUT).await);
        // Upgraded, but the server never answers.
        let base = serve(Router::new().route(
            "/backend/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut s: WebSocket| async move {
                    let _ = s.recv().await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                })
            }),
        ))
        .await;
        assert!(!check(&socket_url(&base).unwrap(), Duration::from_millis(500)).await);
        // Nothing listening.
        assert!(!check("ws://127.0.0.1:9/backend/ws", TIMEOUT).await);
    }
}
