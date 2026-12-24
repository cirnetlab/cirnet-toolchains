use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

use crate::{
    jobs::Manager,
    protocol::{MAX_FRAME, Reply, Request, VERSION},
};

pub(crate) const CONNECT_LIMIT: Duration = Duration::from_secs(5);
const REPLY_LIMIT: Duration = Duration::from_secs(75);
const FRAME_LIMIT: Duration = Duration::from_secs(5);
pub(crate) const MAX_CLIENTS: usize = 12;

pub(crate) fn idle_limit() -> Duration {
    Duration::from_secs(
        std::env::var("CIRNET_TOOLCHAINS_IDLE_SECONDS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| (2..=3600).contains(value))
            .unwrap_or(120),
    )
}

pub(crate) async fn exchange(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    request: &Request,
) -> Result<Reply> {
    timeout(FRAME_LIMIT, send(pipe, request))
        .await
        .context("Request write timed out")??;
    let bytes = timeout(REPLY_LIMIT, receive(pipe))
        .await
        .context("Service reply timed out")??;
    let reply: Reply = serde_json::from_slice(&bytes)?;
    ensure!(
        reply.version == VERSION,
        "Unsupported Toolchains response version"
    );
    Ok(reply)
}

pub(crate) async fn reply_to(mut pipe: impl AsyncRead + AsyncWrite + Unpin, manager: Arc<Manager>) {
    let request = timeout(FRAME_LIMIT, receive(&mut pipe)).await;
    let reply = match request {
        Ok(Ok(bytes)) => match serde_json::from_slice::<Request>(&bytes) {
            Ok(request) if request.version == VERSION => {
                match tokio::task::spawn_blocking(move || manager.dispatch(request.action)).await {
                    Ok(Ok(result)) => Reply::success(result),
                    Ok(Err(error)) => Reply::failure("operation_failed", format!("{error:#}")),
                    Err(_) => {
                        Reply::failure("internal_error", "Service operation failed unexpectedly")
                    }
                }
            }
            Ok(_) => Reply::failure(
                "unsupported_version",
                format!("Use protocol version {VERSION}"),
            ),
            Err(_) => Reply::failure(
                "invalid_request",
                "Request is not a valid Toolchains command",
            ),
        },
        _ => Reply::failure(
            "invalid_frame",
            "Request is missing, oversized or timed out",
        ),
    };
    // Keep the pipe alive until the client has consumed the reply or disconnected.
    if matches!(
        timeout(FRAME_LIMIT, send_reply(&mut pipe, &reply)).await,
        Ok(Ok(()))
    ) {
        let _ = timeout(FRAME_LIMIT, pipe.read_u8()).await;
    }
}

async fn send_reply(pipe: &mut (impl AsyncWrite + Unpin), reply: &Reply) -> Result<()> {
    let data = serde_json::to_vec(reply)?;
    if data.len() > MAX_FRAME {
        return send(
            pipe,
            &Reply::failure(
                "response_too_large",
                "Use a paged workspace request or query an individual job.",
            ),
        )
        .await;
    }
    write_frame(pipe, &data).await
}

async fn send(pipe: &mut (impl AsyncWrite + Unpin), value: &impl serde::Serialize) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    write_frame(pipe, &data).await
}

async fn write_frame(pipe: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> Result<()> {
    ensure!(
        !data.is_empty() && data.len() <= MAX_FRAME,
        "Toolchains frame exceeds size limit"
    );
    pipe.write_u32_le(data.len() as u32).await?;
    pipe.write_all(data).await?;
    Ok(())
}

async fn receive(pipe: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let len = pipe.read_u32_le().await? as usize;
    ensure!(
        (1..=MAX_FRAME).contains(&len),
        "Invalid Toolchains frame length"
    );
    let mut bytes = vec![0; len];
    pipe.read_exact(&mut bytes).await?;
    Ok(bytes)
}
