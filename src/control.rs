//! Authenticated, loopback-only control of this running player. No LAN authority.
use std::collections::VecDeque;
use std::io::{Cursor, Read as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use furumi_control_protocol::{
    API_VERSION, ClientMessage, Command, Discovery, LikedRadioSeed, MAX_MESSAGE_BYTES,
    ServerMessage, Snapshot,
};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

#[path = "control_art.rs"]
pub(crate) mod art;
#[path = "control_spectrum.rs"]
mod spectrum;
pub(crate) use spectrum::Spectrum;

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;

#[derive(Debug)]
pub struct Request {
    pub id: String,
    pub command: Command,
    pub reply: ReplySender,
}

pub type ReplySender = oneshot::Sender<std::result::Result<Reply, String>>;

#[derive(Debug)]
pub enum Reply {
    Done,
    LikedRadioSeed(LikedRadioSeed),
}

#[derive(Clone)]
pub struct Published {
    pub snapshot: Snapshot,
    /// Local-only, never serialized. Artwork requests must match the current ID.
    pub(crate) artwork: art::Source,
    pub(crate) radio_profile: Result<String, &'static str>,
}

struct Queued {
    id: String,
    command: Command,
    reply: oneshot::Sender<ServerMessage>,
}

pub struct Service {
    state: watch::Sender<Published>,
    pub(crate) spectrum: Spectrum,
    task: JoinHandle<()>,
    discovery: PathBuf,
    token: String,
}

impl Service {
    pub async fn start(
        initial: Published,
        events: mpsc::UnboundedSender<crate::app::event::AppEvent>,
        library: Arc<crate::library::Library>,
        federation: Arc<crate::federation::Federation>,
    ) -> Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let (discovery, token) = tokio::task::spawn_blocking(move || -> Result<_> {
            let path = furumi_control_protocol::discovery_path()
                .context("no application data directory")?;
            let token = rand::random::<[u8; 32]>()
                .map(|byte| format!("{byte:02x}"))
                .concat();
            write_discovery(
                &path,
                &Discovery {
                    api_version: API_VERSION,
                    port,
                    token: token.clone(),
                },
            )?;
            Ok((path, token))
        })
        .await??;
        let (state, receiver) = watch::channel(initial);
        let (commands, queue) = mpsc::channel(32);
        let secret = token.clone();
        let covers = art::Covers::new(library.clone(), federation);
        let spectrum = Spectrum::default();
        let frames = spectrum.frames.clone();
        let task = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            tasks.spawn(broker(queue, events));
            let clients = Arc::new(tokio::sync::Semaphore::new(8));
            loop {
                tokio::select! {
                    connection = listener.accept() => {
                        let Ok((socket, _)) = connection else { break };
                        let Ok(permit) = clients.clone().try_acquire_owned() else { continue };
                        let (state, token, commands, covers) = (receiver.clone(), secret.clone(), commands.clone(), covers.clone());
                        let frames = frames.clone();
                        let library = library.clone();
                        tasks.spawn(async move {
                            let _permit = permit;
                            // Connection errors are deliberately not logged with private metadata.
                            let _ = session(socket, &token, state, commands, covers, frames, library).await;
                        });
                    }
                    _ = tasks.join_next(), if !tasks.is_empty() => {}
                }
            }
        });
        Ok(Self {
            state,
            spectrum,
            task,
            discovery,
            token,
        })
    }

    pub fn publish(&self, value: Published) {
        self.state.send_replace(value);
    }

    pub async fn shutdown(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
        let (path, token) = (self.discovery.clone(), std::mem::take(&mut self.token));
        let _ = tokio::task::spawn_blocking(move || remove_discovery(&path, &token)).await;
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
        if self.token.is_empty() {
            return;
        }
        let (path, token) = (self.discovery.clone(), self.token.clone());
        // Avoid filesystem work during terminal teardown and never remove a successor's endpoint.
        let _ = std::thread::Builder::new()
            .name("control-cleanup".into())
            .spawn(move || remove_discovery(&path, &token));
    }
}

fn remove_discovery(path: &std::path::Path, token: &str) {
    if std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Discovery>(&bytes).ok())
        .is_some_and(|current| current.token == token)
    {
        let _ = std::fs::remove_file(path);
    }
}

fn write_discovery(path: &std::path::Path, value: &Discovery) -> Result<()> {
    let parent = path.parent().context("invalid control endpoint path")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    use std::io::Write as _;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

async fn broker(
    mut queue: mpsc::Receiver<Queued>,
    events: mpsc::UnboundedSender<crate::app::event::AppEvent>,
) {
    // A reconnect/retry with the same ID never toggles pause or seeks twice.
    let mut recent: VecDeque<(String, Command, ServerMessage)> = VecDeque::new();
    while let Some(request) = queue.recv().await {
        if let Some((_, command, result)) = recent.iter().find(|(id, _, _)| id == &request.id) {
            let result = if command == &request.command {
                result.clone()
            } else {
                failure(
                    request.id.clone(),
                    "request ID already used for another command",
                )
            };
            let _ = request.reply.send(result);
            continue;
        }
        let (tx, rx) = oneshot::channel();
        let result = if events
            .send(crate::app::event::AppEvent::Control(Request {
                id: request.id.clone(),
                command: request.command.clone(),
                reply: tx,
            }))
            .is_err()
        {
            Err("player unavailable".into())
        } else {
            tokio::time::timeout(Duration::from_secs(5), rx)
                .await
                .map_err(|_| "command timed out; result unknown".to_string())
                .and_then(|reply| reply.map_err(|_| "player unavailable".to_string()))
                .and_then(|result| result)
        };
        let result = match result {
            Ok(Reply::Done) => ServerMessage::Result {
                id: request.id.clone(),
                accepted: true,
                error: None,
            },
            Ok(Reply::LikedRadioSeed(seed)) => ServerMessage::LikedRadioSeed {
                id: request.id.clone(),
                seed,
            },
            Err(error) => failure(request.id.clone(), &error),
        };
        if recent.len() == 256 {
            recent.pop_front();
        }
        recent.push_back((request.id, request.command, result.clone()));
        let _ = request.reply.send(result);
    }
}

fn failure(id: String, message: &str) -> ServerMessage {
    ServerMessage::Result {
        id,
        accepted: false,
        error: Some(message.into()),
    }
}

#[expect(
    clippy::result_large_err,
    reason = "tungstenite fixes the handshake callback error to an HTTP response"
)]
fn native_handshake(
    request: &tokio_tungstenite::tungstenite::handshake::server::Request,
    response: tokio_tungstenite::tungstenite::handshake::server::Response,
) -> std::result::Result<
    tokio_tungstenite::tungstenite::handshake::server::Response,
    tokio_tungstenite::tungstenite::handshake::server::ErrorResponse,
> {
    // Browser pages cannot use localhost as an ambient control channel.
    if request.headers().contains_key("origin") {
        let mut denied = tokio_tungstenite::tungstenite::handshake::server::ErrorResponse::new(
            Some("native clients only".into()),
        );
        *denied.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
        Err(denied)
    } else {
        Ok(response)
    }
}

async fn session(
    socket: TcpStream,
    token: &str,
    mut state: watch::Receiver<Published>,
    commands: mpsc::Sender<Queued>,
    covers: Arc<art::Covers>,
    frames: watch::Sender<spectrum::Frame>,
    library: Arc<crate::library::Library>,
) -> Result<()> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(16 * 1024))
        .max_frame_size(Some(16 * 1024));
    let mut socket = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::accept_hdr_async_with_config(socket, native_handshake, Some(config)),
    )
    .await??;
    let auth = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await?
        .context("missing authentication")??;
    let authenticated = matches!(auth, Message::Text(ref data) if matches!(serde_json::from_str::<ClientMessage>(data), Ok(ClientMessage::Authenticate {token: supplied, api_version}) if api_version == API_VERSION && supplied == token));
    ensure!(authenticated, "authentication failed");
    let mut jobs = JoinSet::new();
    let mut choices = JoinSet::new();
    let mut pending_cover: Option<(String, String)> = None;
    let mut spectrum_subscription = None;
    let initial = state.borrow_and_update().snapshot.clone();
    send(
        &mut socket,
        ServerMessage::Snapshot {
            snapshot: Box::new(initial),
        },
    )
    .await?;
    loop {
        tokio::select! {
            Some(frame) = spectrum::next_frame(&mut spectrum_subscription) => {
                send(&mut socket, frame).await?;
            }
            Some(done) = choices.join_next(), if !choices.is_empty() => {
                send(&mut socket, done?).await?;
            }
            Some(done) = jobs.join_next(), if !jobs.is_empty() => {
                if let Ok((id, artwork_id, png_base64)) = done
                    && pending_cover.as_ref().is_some_and(|(i, key)| i == &id && key == &artwork_id)
                {
                    pending_cover = None;
                    let current = state.borrow().snapshot.track.as_ref().and_then(|t| t.artwork_id.as_ref()) == Some(&artwork_id);
                    let reply = if current { ServerMessage::Artwork { id, artwork_id, png_base64 } } else { failure(id, "artwork is no longer current") };
                    send(&mut socket, reply).await?;
                }
            }
            changed = state.changed() => {
                if changed.is_err() { break; }
                let snapshot = state.borrow_and_update().snapshot.clone();
                if pending_cover.as_ref().is_some_and(|(_, key)| snapshot.track.as_ref().and_then(|t| t.artwork_id.as_ref()) != Some(key)) {
                    jobs.abort_all();
                    if let Some((id, _)) = pending_cover.take() {
                        send(&mut socket, failure(id, "artwork is no longer current")).await?;
                    }
                }
                send(&mut socket, ServerMessage::Snapshot { snapshot: Box::new(snapshot) }).await?;
            }
            message = socket.next() => {
                let Some(message) = message else { break };
                let data = match message? {
                    Message::Text(data) => data,
                    Message::Ping(data) => { socket.send(Message::Pong(data)).await?; continue; }
                    Message::Close(_) => break,
                    _ => continue,
                };
                let (id, command) = match serde_json::from_str(&data)? {
                    ClientMessage::Command { id, command } => (id, command),
                    ClientMessage::SubscribeSpectrum { enabled } => {
                        if enabled {
                            spectrum_subscription.get_or_insert_with(|| frames.subscribe());
                        } else {
                            spectrum_subscription = None;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        continue;
                    }
                    ClientMessage::Authenticate { .. } => bail!("already authenticated"),
                };
                ensure!(!id.is_empty() && id.len() <= 128, "invalid request ID");
                let result = if let Command::RadioChoices { pinned, previous } = command {
                    // Decoding four covers must leave the session free to send heartbeats
                    // and handle transport controls. Allow one draw per connection.
                    if !choices.is_empty() {
                        Some(failure(id, "Still loading liked tracks"))
                    } else {
                        match state.borrow().radio_profile.clone() {
                            Ok(profile) => {
                                let library = library.clone();
                                choices.spawn_blocking(move || match crate::app::radio::pick_grid(&library, &profile, &pinned, &previous) {
                                    Ok(choices) => ServerMessage::RadioChoices { id, choices },
                                    Err(error) => failure(id, &error.to_string()),
                                });
                                None
                            }
                            Err(reason) => Some(failure(id, reason)),
                        }
                    }
                } else if let Command::Artwork { artwork_id, federation } = command {
                    let source = {
                        let current = state.borrow();
                        current.snapshot.track.as_ref().is_some_and(|t| t.artwork_id.as_ref() == Some(&artwork_id)).then(|| current.artwork.clone())
                    };
                    if let Some(source) = source {
                        if let Some((previous, _)) = pending_cover.take() {
                            jobs.abort_all();
                            send(&mut socket, failure(previous, "artwork request superseded")).await?;
                        }
                        pending_cover = Some((id.clone(), artwork_id.clone()));
                        let covers = covers.clone();
                        jobs.spawn(async move {
                            let data = covers.get(&artwork_id, source, federation).await;
                            (id, artwork_id, data)
                        });
                        None
                    } else {
                        Some(failure(id, "artwork is no longer current"))
                    }
                } else {
                    let (reply, result) = oneshot::channel();
                    if commands.try_send(Queued { id: id.clone(), command, reply }).is_err() {
                        Some(failure(id, "control queue busy"))
                    } else {
                        Some(result.await?)
                    }
                };
                if let Some(result) = result { send(&mut socket, result).await?; }
                // Bound a malfunctioning client's event and artwork request rate.
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
    Ok(())
}

async fn send(
    socket: &mut tokio_tungstenite::WebSocketStream<TcpStream>,
    message: ServerMessage,
) -> Result<()> {
    let encoded = serde_json::to_string(&message)?;
    ensure!(encoded.len() <= MAX_MESSAGE_BYTES, "snapshot too large");
    tokio::time::timeout(
        Duration::from_secs(3),
        socket.send(Message::Text(encoded.into())),
    )
    .await??;
    Ok(())
}

fn artwork(path: &std::path::Path) -> Result<String> {
    let image = resized_cover(path, 384)?;
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(png.into_inner()))
}

pub(crate) fn radio_cover(path: &std::path::Path) -> Result<String> {
    let image = resized_cover(path, furumi_control_protocol::RADIO_COVER_SIZE)?.into_rgb8();
    Ok(base64::engine::general_purpose::STANDARD.encode(image.into_raw()))
}

fn resized_cover(path: &std::path::Path, size: u32) -> Result<image::DynamicImage> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(10 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 10 * 1024 * 1024, "artwork too large");
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader
        .decode()?
        .resize_to_fill(size, size, image::imageops::FilterType::Triangle))
}

pub async fn cli(args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: furumi ctl status|devices|watch|play-pause|next|previous|seek SECONDS|volume-up|volume-down|transfer DEVICE_ID|shuffle|repeat|radio\n       furumi ctl artwork [--federation] [--output FILE.png]";
    if args.is_empty() || args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let mode = args.first().map(String::as_str).context(USAGE)?;
    let argument = || args.get(1).cloned().context("missing command argument");
    let command = match mode {
        "status" | "devices" | "watch" | "artwork" => None,
        "shuffle" => Some(Command::ToggleShuffle),
        "repeat" => Some(Command::CycleRepeat),
        "radio" => Some(Command::StartRadio),
        "play-pause" => Some(Command::PlayPause),
        "next" => Some(Command::Next),
        "previous" => Some(Command::Previous),
        "seek" => Some(Command::Seek {
            seconds: argument()?.parse()?,
        }),
        "volume-up" => Some(Command::VolumeUp),
        "volume-down" => Some(Command::VolumeDown),
        "transfer" => Some(Command::Transfer {
            device_id: argument()?,
        }),
        _ => bail!("unknown control command: {mode}"),
    };
    let mut federated_art = false;
    let mut art_output = None;
    if mode == "artwork" {
        let mut options = args[1..].iter();
        while let Some(option) = options.next() {
            match option.as_str() {
                "--federation" => federated_art = true,
                "--output" if art_output.is_none() => {
                    art_output = Some(PathBuf::from(
                        options.next().context("missing output file")?,
                    ))
                }
                other => bail!("unknown or duplicate artwork option: {other}"),
            }
        }
    }
    let path =
        furumi_control_protocol::discovery_path().context("no application data directory")?;
    let endpoint: Discovery = serde_json::from_slice(
        &tokio::fs::read(path)
            .await
            .context("Furumi is not running (no control endpoint)")?,
    )?;
    ensure!(
        endpoint.api_version == API_VERSION,
        "incompatible control API"
    );
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(3),
        tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{}", endpoint.port)),
    )
    .await??;
    socket
        .send(Message::Text(
            serde_json::to_string(&ClientMessage::Authenticate {
                token: endpoint.token,
                api_version: API_VERSION,
            })?
            .into(),
        ))
        .await?;
    let mut has_command = command.is_some();
    let request_id = format!("cli-{:032x}", rand::random::<u128>());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    if let Some(command) = command {
        let request = ClientMessage::Command {
            id: request_id.clone(),
            command,
        };
        socket
            .send(Message::Text(serde_json::to_string(&request)?.into()))
            .await?;
    }
    loop {
        let read_until = if mode == "artwork" {
            deadline
        } else {
            tokio::time::Instant::now() + Duration::from_secs(10)
        };
        let message = tokio::time::timeout_at(read_until, socket.next())
            .await?
            .context("player disconnected")??;
        let Message::Text(text) = message else {
            continue;
        };
        let message: ServerMessage = serde_json::from_str(&text)?;
        match message {
            ServerMessage::Snapshot { snapshot } if mode == "artwork" && !has_command => {
                let artwork_id = snapshot
                    .track
                    .and_then(|t| t.artwork_id)
                    .context("no artwork available for the current track")?;
                let request = ClientMessage::Command {
                    id: request_id.clone(),
                    command: Command::Artwork {
                        artwork_id,
                        federation: federated_art,
                    },
                };
                socket
                    .send(Message::text(serde_json::to_string(&request)?))
                    .await?;
                has_command = true;
            }
            ServerMessage::Artwork { id, png_base64, .. } if id == request_id => {
                if let Some(path) = art_output {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(png_base64.context("artwork not found")?)?;
                    tokio::task::spawn_blocking(move || -> Result<()> {
                        use std::io::Write as _;
                        let directory = path
                            .parent()
                            .filter(|p| !p.as_os_str().is_empty())
                            .unwrap_or(std::path::Path::new("."));
                        let mut file = tempfile::NamedTempFile::new_in(directory)?;
                        file.write_all(&bytes)?;
                        file.persist_noclobber(&path)
                            .map_err(|e| e.error)
                            .context("could not create artwork output file")?;
                        Ok(())
                    })
                    .await??;
                } else {
                    println!("{text}");
                }
                return Ok(());
            }
            ServerMessage::Snapshot { snapshot } if !has_command => {
                if mode == "devices" {
                    println!("{}", serde_json::to_string(&snapshot.devices)?);
                } else {
                    println!("{}", serde_json::to_string(&snapshot)?);
                }
                if mode != "watch" {
                    return Ok(());
                }
            }
            ServerMessage::Result {
                accepted, error, ..
            } => {
                println!("{text}");
                ensure!(
                    accepted,
                    "{}",
                    error.unwrap_or_else(|| "command rejected".into())
                );
                return Ok(());
            }
            _ => {}
        }
    }
}
