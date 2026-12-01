//! Streamable HTTP for native clients on the same machine.

use std::env::{self, VarError};
use std::net::Ipv4Addr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use rmcp::model::ProtocolVersion;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use uuid::Uuid;

use super::{Backend, McpServer, presence};

#[derive(Clone)]
struct Access {
    token: Arc<str>,
    backend: Arc<Backend>,
}

pub(super) async fn serve(server: McpServer, port: u16) -> Result<(), String> {
    let configured_token = configured_token()?;
    let token: Arc<str> =
        configured_token.as_deref().map_or_else(|| Arc::from(Uuid::new_v4().simple().to_string()), Arc::from);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|error| format!("无法监听 MCP HTTP 端口 {port}：{error}"))?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(["127.0.0.1", "localhost"])
        .with_json_response(true);
    let shutdown = config.cancellation_token.clone();
    let backend = server.backend.clone();
    let service = StreamableHttpService::<_, LocalSessionManager>::new(
        move || Ok(server.new_connection()),
        Arc::default(),
        config,
    );

    eprintln!("MCP Streamable HTTP: http://{address}/mcp");
    if configured_token.is_none() {
        eprintln!("MCP Bearer token: {token}");
    }

    let app = Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(Access { token, backend }, authorize));
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            if let Err(error) = tokio::signal::ctrl_c().await {
                eprintln!("无法监听 MCP HTTP 停止信号：{error}");
            }
            shutdown.cancel();
        })
        .await
        .map_err(|error| format!("MCP HTTP 服务已停止：{error}"))
}

fn configured_token() -> Result<Option<String>, String> {
    let invalid = || "AERO_MCP_TOKEN 必须是至少 32 个字符的有效 Bearer token。".to_owned();
    let token = match env::var("AERO_MCP_TOKEN") {
        Ok(token) => token,
        Err(VarError::NotPresent) => return Ok(None),
        Err(VarError::NotUnicode(_)) => return Err(invalid()),
    };
    let unpadded = token.trim_end_matches('=');
    if unpadded.len() < 32
        || !unpadded.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/')
        })
    {
        return Err(invalid());
    }
    Ok(Some(token))
}

async fn authorize(State(access): State<Access>, mut request: Request, next: Next) -> Response {
    // The CLI serves native clients only, so no browser Origin is trusted.
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let authorization = request.headers().get_all(header::AUTHORIZATION);
    let mut values = authorization.iter();
    let bearer = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, bearer)| bearer.trim_start_matches(' '));
    if values.next().is_none()
        && bearer.is_some_and(|bearer| bool::from(bearer.as_bytes().ct_eq(access.token.as_bytes())))
    {
        request.headers_mut().remove(header::AUTHORIZATION);
        let stateless = request.method() == Method::POST
            && request.headers().get("MCP-Protocol-Version").is_some_and(|version| {
                version.as_bytes() == ProtocolVersion::V_2026_07_28.as_str().as_bytes()
            });
        let _activity = stateless.then(|| access.backend.record_presence(presence::Kind::Request));
        next.run(request).await
    } else {
        (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")]).into_response()
    }
}
