//! Reconnecting authenticated local client. Commands are never replayed across
//! disconnects: a non-idempotent PlayPause must not become a second toggle.
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use furumi_control_protocol::{
    API_VERSION, ClientMessage, Discovery, MAX_MESSAGE_BYTES, ServerMessage, discovery_path,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

#[derive(Debug)]
pub enum Update {
    Message(Box<ServerMessage>),
    Disconnected,
}

pub async fn run(
    mut commands: mpsc::Receiver<ClientMessage>,
    updates: mpsc::Sender<Update>,
    endpoint_path: Option<PathBuf>,
    spectrum: watch::Sender<Option<crate::spectrum::Frame>>,
) {
    loop {
        while commands.try_recv().is_ok() {}
        if updates.is_closed() {
            return;
        }
        let _ = session(&mut commands, &updates, endpoint_path.clone(), &spectrum).await;
        spectrum.send_replace(None);
        if updates.send(Update::Disconnected).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn session(
    commands: &mut mpsc::Receiver<ClientMessage>,
    updates: &mpsc::Sender<Update>,
    endpoint_path: Option<PathBuf>,
    spectrum: &watch::Sender<Option<crate::spectrum::Frame>>,
) -> Result<()> {
    let path = endpoint_path
        .or_else(discovery_path)
        .context("Furumi data directory unavailable")?;
    let bytes = tokio::fs::read(path).await?;
    if bytes.len() > 4096 {
        bail!("invalid discovery size");
    }
    let endpoint: Discovery = serde_json::from_slice(&bytes)?;
    if endpoint.api_version != API_VERSION || endpoint.port == 0 {
        bail!("unsupported local API version");
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(3),
        tokio_tungstenite::connect_async_with_config(
            format!("ws://127.0.0.1:{}", endpoint.port),
            Some(config),
            false,
        ),
    )
    .await??;
    socket
        .send(Message::text(serde_json::to_string(
            &ClientMessage::Authenticate {
                token: endpoint.token,
                api_version: API_VERSION,
            },
        )?))
        .await?;
    // Only a valid snapshot establishes the authenticated session.
    let first = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await?
        .context("Furumi disconnected")??;
    let message: ServerMessage = serde_json::from_slice(&first.into_data())?;
    if !matches!(&message,ServerMessage::Snapshot{snapshot} if snapshot.api_version==API_VERSION) {
        bail!("missing initial snapshot");
    }
    updates.send(Update::Message(Box::new(message))).await?;
    loop {
        tokio::select! {
            item=tokio::time::timeout(Duration::from_secs(4),socket.next()) => {
                let message=item?.context("Furumi disconnected")??;
                match message {
                    Message::Text(text)=> {
                        let message=serde_json::from_str(&text)?;
                        forward(message,updates,spectrum).await?;
                    },
                    Message::Close(_)=>return Ok(()),
                    Message::Ping(data)=> {socket.send(Message::Pong(data)).await?;},
                    _=>{}
                }
            }
            command=commands.recv()=> {
                let Some(command)=command else{return Ok(())};
                tokio::time::timeout(Duration::from_secs(2),socket.send(Message::text(serde_json::to_string(&command)?))).await??;
            }
        }
    }
}

async fn forward(
    message: ServerMessage,
    updates: &mpsc::Sender<Update>,
    spectrum: &watch::Sender<Option<crate::spectrum::Frame>>,
) -> Result<()> {
    match message {
        ServerMessage::Spectrum {
            epoch,
            sequence,
            bands,
        } => {
            spectrum.send_replace(Some(crate::spectrum::Frame {
                epoch,
                sequence,
                bands,
            }));
        }
        message => updates.send(Update::Message(Box::new(message))).await?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn spectrum_bursts_replace_latest_instead_of_queuing_before_command_results() {
        let (updates, mut receiver) = mpsc::channel(1);
        let (spectrum, latest) = watch::channel(None);
        for sequence in 1..=1000 {
            forward(
                ServerMessage::Spectrum {
                    epoch: 1,
                    sequence,
                    bands: Some([99; 31]),
                },
                &updates,
                &spectrum,
            )
            .await
            .unwrap();
        }
        forward(
            ServerMessage::Result {
                id: "transport".into(),
                accepted: true,
                error: None,
            },
            &updates,
            &spectrum,
        )
        .await
        .unwrap();
        assert!(
            matches!(receiver.recv().await,Some(Update::Message(message)) if matches!(*message,ServerMessage::Result{..}))
        );
        assert_eq!(latest.borrow().as_ref().unwrap().sequence, 1000);
    }
}
