use super::*;

#[test]
fn browser_handshakes_are_rejected_and_discovery_replaces_only_its_file() {
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    let request = Request::builder()
        .header("Origin", "https://example.invalid")
        .body(())
        .unwrap();
    assert!(native_handshake(&request, Response::new(())).is_err());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("endpoint.json");
    for port in [1234, 4567] {
        write_discovery(
            &path,
            &Discovery {
                api_version: API_VERSION,
                port,
                token: "private".into(),
            },
        )
        .unwrap();
        let read: Discovery = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(read.port, port);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

type TestConnection = (
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    mpsc::Receiver<Queued>,
    watch::Sender<Published>,
    JoinHandle<()>,
);

#[test]
fn older_local_snapshots_do_not_advertise_liked_radio() {
    let snapshot =
        crate::app::control::published(&crate::app::state::AppState::default(), 1).snapshot;
    let mut legacy = serde_json::to_value(snapshot).unwrap();
    assert_eq!(
        legacy
            .as_object_mut()
            .unwrap()
            .remove("liked_radio_supported"),
        Some(true.into())
    );
    assert_eq!(
        legacy
            .as_object_mut()
            .unwrap()
            .remove("radio_picker_supported"),
        Some(true.into())
    );
    let decoded: Snapshot = serde_json::from_value(legacy).unwrap();
    assert!(!decoded.radio_picker_supported);
    assert!(!decoded.liked_radio_supported);
    assert!(decoded.radio.request_id.is_none());
}

async fn connect() -> TestConnection {
    connect_with(art::Covers::with(|_, _| Box::pin(async { None }))).await
}

async fn connect_with(covers: Arc<art::Covers>) -> TestConnection {
    connect_with_spectrum(covers, Spectrum::default().frames).await
}

async fn connect_with_spectrum(
    covers: Arc<art::Covers>,
    frames: watch::Sender<spectrum::Frame>,
) -> TestConnection {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let (state, receiver) = watch::channel(crate::app::control::published(
        &crate::app::state::AppState::default(),
        1,
    ));
    let (commands, queue) = mpsc::channel(8);
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let library =
            Arc::new(crate::library::Library::open(std::path::Path::new(":memory:")).unwrap());
        let _ = session(
            socket, "secret", receiver, commands, covers, frames, library,
        )
        .await;
    });
    let socket = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}"))
        .await
        .unwrap()
        .0;
    (socket, queue, state, task)
}

#[tokio::test]
async fn authentication_required_and_wrong_tokens_cannot_dispatch() {
    for token in ["wrong", ""] {
        let (mut socket, mut queue, _state, task) = connect().await;
        socket
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Authenticate {
                    token: token.into(),
                    api_version: API_VERSION,
                })
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();
        task.await.unwrap();
        assert!(queue.recv().await.is_none());
        assert!(!matches!(socket.next().await, Some(Ok(Message::Text(_)))));
    }
}

#[tokio::test]
async fn authenticated_session_streams_idle_state_and_routes_commands() {
    let (mut socket, mut queue, state, task) = connect().await;
    socket
        .send(Message::Text(
            serde_json::to_string(&ClientMessage::Authenticate {
                token: "secret".into(),
                api_version: API_VERSION,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let Message::Text(initial) = socket.next().await.unwrap().unwrap() else {
        panic!()
    };
    let ServerMessage::Snapshot { snapshot } = serde_json::from_str(&initial).unwrap() else {
        panic!()
    };
    assert!(!snapshot.playing);
    assert_eq!(snapshot.devices.len(), 1);
    let mut changed = state.borrow().clone();
    changed.snapshot.revision = 2;
    state.send_replace(changed);
    let Message::Text(next) = socket.next().await.unwrap().unwrap() else {
        panic!()
    };
    assert!(
        matches!(serde_json::from_str::<ServerMessage>(&next).unwrap(), ServerMessage::Snapshot { snapshot } if snapshot.revision == 2)
    );
    socket
        .send(Message::Text(
            serde_json::to_string(&ClientMessage::Command {
                id: "press-1".into(),
                command: Command::VolumeUp,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let command = queue.recv().await.unwrap();
    assert_eq!(command.command, Command::VolumeUp);
    command
        .reply
        .send(ServerMessage::Result {
            id: command.id,
            accepted: true,
            error: None,
        })
        .unwrap();
    assert!(matches!(socket.next().await, Some(Ok(Message::Text(_)))));
    task.abort();
}

#[tokio::test]
async fn retrying_a_liked_radio_pick_returns_the_same_preview_without_a_second_draw() {
    let (commands, queue) = mpsc::channel(8);
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(broker(queue, events));
    let seed = LikedRadioSeed {
        key: "lib:7".into(),
        title: "One".into(),
        artist: "Two".into(),
    };
    for attempt in 0..2 {
        let (tx, rx) = oneshot::channel();
        commands
            .send(Queued {
                id: "pick".into(),
                command: Command::PickLikedRadioSeed {
                    exclude: None,
                    replace_request_id: None,
                },
                reply: tx,
            })
            .await
            .unwrap();
        if attempt == 0 {
            let Some(crate::app::event::AppEvent::Control(request)) = event_rx.recv().await else {
                panic!()
            };
            assert_eq!(request.id, "pick");
            request
                .reply
                .send(Ok(Reply::LikedRadioSeed(seed.clone())))
                .unwrap();
        }
        assert!(
            matches!(rx.await.unwrap(), ServerMessage::LikedRadioSeed { id, seed: picked } if id == "pick" && picked == seed)
        );
    }
    assert!(event_rx.try_recv().is_err());
    task.abort();
}

#[tokio::test]
async fn repeated_ids_are_deduplicated_across_clients_and_payload_changes_rejected() {
    let (commands, queue) = mpsc::channel(8);
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(broker(queue, events));
    let (tx, rx) = oneshot::channel();
    commands
        .send(Queued {
            id: "one".into(),
            command: Command::PlayPause,
            reply: tx,
        })
        .await
        .unwrap();
    let crate::app::event::AppEvent::Control(event) = event_rx.recv().await.unwrap() else {
        panic!()
    };
    event.reply.send(Ok(Reply::Done)).unwrap();
    assert!(matches!(
        rx.await.unwrap(),
        ServerMessage::Result { accepted: true, .. }
    ));
    for command in [Command::PlayPause, Command::Next] {
        let expected = command == Command::PlayPause;
        let (tx, rx) = oneshot::channel();
        commands
            .send(Queued {
                id: "one".into(),
                command,
                reply: tx,
            })
            .await
            .unwrap();
        assert!(
            matches!(rx.await.unwrap(), ServerMessage::Result { accepted, .. } if accepted == expected)
        );
        assert!(event_rx.try_recv().is_err());
    }
    task.abort();
}

#[tokio::test]
async fn artwork_references_never_accept_paths_from_clients() {
    let (mut socket, _queue, _state, task) = connect().await;
    for message in [
        ClientMessage::Authenticate {
            token: "secret".into(),
            api_version: API_VERSION,
        },
        ClientMessage::Command {
            id: "art".into(),
            command: Command::Artwork {
                artwork_id: "../../private-file".into(),
                federation: true,
            },
        },
    ] {
        socket
            .send(Message::Text(
                serde_json::to_string(&message).unwrap().into(),
            ))
            .await
            .unwrap();
    }
    socket.next().await.unwrap().unwrap();
    let Message::Text(reply) = socket.next().await.unwrap().unwrap() else {
        panic!()
    };
    assert!(matches!(
        serde_json::from_str::<ServerMessage>(&reply).unwrap(),
        ServerMessage::Result {
            accepted: false,
            ..
        }
    ));
    task.abort();
}

#[test]
fn artwork_is_bounded_and_scaled_without_audio_or_user_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cover.png");
    image::RgbImage::from_pixel(4, 4, image::Rgb([10, 20, 30]))
        .save(&path)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD
        .decode(artwork(&path).unwrap())
        .unwrap();
    let decoded = image::load_from_memory(&data).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (384, 384));
}

#[tokio::test]
async fn slow_federated_art_is_opt_in_and_playback_commands_still_work() {
    use furumi_control_protocol::Track;
    let (lookup_tx, mut lookups) = mpsc::unbounded_channel();
    let ready = Arc::new(tokio::sync::Notify::new());
    let ready_worker = ready.clone();
    let covers = art::Covers::with(move |_, federation| {
        lookup_tx.send(federation).unwrap();
        let ready = ready_worker.clone();
        Box::pin(async move {
            if !federation {
                return None;
            }
            ready.notified().await;
            Some("cG5n".into())
        })
    });
    let (mut socket, mut commands, state, task) = connect_with(covers).await;
    state.send_modify(|p| {
        p.snapshot.track = Some(Track {
            key: "song".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            year: None,
            liked: None,
            artwork_id: Some("cover".into()),
        })
    });
    let auth = ClientMessage::Authenticate {
        token: "secret".into(),
        api_version: API_VERSION,
    };
    socket
        .send(Message::text(serde_json::to_string(&auth).unwrap()))
        .await
        .unwrap();
    socket.next().await.unwrap().unwrap();
    assert!(lookups.try_recv().is_err());
    let command = |id: &str, command| {
        Message::text(
            serde_json::to_string(&ClientMessage::Command {
                id: id.into(),
                command,
            })
            .unwrap(),
        )
    };
    for allow in [false, true] {
        socket
            .send(command(
                "art",
                Command::Artwork {
                    artwork_id: "cover".into(),
                    federation: allow,
                },
            ))
            .await
            .unwrap();
        assert_eq!(lookups.recv().await, Some(allow));
        if !allow {
            let reply = socket.next().await.unwrap().unwrap().into_data();
            assert!(matches!(
                serde_json::from_slice(&reply).unwrap(),
                ServerMessage::Artwork {
                    png_base64: None,
                    ..
                }
            ));
        }
    }
    socket
        .send(command("pause", Command::PlayPause))
        .await
        .unwrap();
    let pending = tokio::time::timeout(Duration::from_secs(2), commands.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.command, Command::PlayPause);
    pending
        .reply
        .send(ServerMessage::Result {
            id: pending.id,
            accepted: true,
            error: None,
        })
        .unwrap();
    let reply = socket.next().await.unwrap().unwrap().into_data();
    assert!(matches!(
        serde_json::from_slice(&reply).unwrap(),
        ServerMessage::Result { accepted: true, .. }
    ));
    ready.notify_one();
    let reply = socket.next().await.unwrap().unwrap().into_data();
    assert!(matches!(
        serde_json::from_slice(&reply).unwrap(),
        ServerMessage::Artwork {
            png_base64: Some(_),
            ..
        }
    ));
    task.abort();
}

#[tokio::test]
async fn simultaneous_cover_requests_share_the_fetch() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let covers = art::Covers::with(move |_, _| {
        count.fetch_add(1, Ordering::Relaxed);
        Box::pin(async {
            tokio::task::yield_now().await;
            Some("cover".into())
        })
    });
    let fetch = || covers.get("album", art::Source::default(), true);
    let (a, b) = tokio::join!(fetch(), fetch());
    assert_eq!(a.as_deref(), Some("cover"));
    assert_eq!(a, b);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn spectrum_subscriptions_are_advertised_idempotent_and_connection_scoped() {
    let mut spectrum = Spectrum::default();
    let covers = art::Covers::with(|_, _| Box::pin(async { None }));
    let (mut socket, _commands, _state, task) =
        connect_with_spectrum(covers, spectrum.frames.clone()).await;
    let auth = ClientMessage::Authenticate {
        token: "secret".into(),
        api_version: API_VERSION,
    };
    socket
        .send(Message::text(serde_json::to_string(&auth).unwrap()))
        .await
        .unwrap();
    let initial = socket.next().await.unwrap().unwrap().into_data();
    let mut old_message: serde_json::Value = serde_json::from_slice(&initial).unwrap();
    assert_eq!(
        old_message["snapshot"]
            .as_object_mut()
            .unwrap()
            .remove("spectrum_supported"),
        Some(true.into())
    );
    assert!(
        matches!(serde_json::from_value(old_message).unwrap(), ServerMessage::Snapshot { snapshot } if !snapshot.spectrum_supported)
    );
    let at = std::time::Instant::now();
    spectrum.sample(at, &[1.0; 31]);
    assert_eq!(spectrum.frames.receiver_count(), 0);
    for (index, enabled) in [true, true, false, true].into_iter().enumerate() {
        let subscribe = ClientMessage::SubscribeSpectrum { enabled };
        socket
            .send(Message::text(serde_json::to_string(&subscribe).unwrap()))
            .await
            .unwrap();
        // A pong is a barrier on the socket following this subscription change.
        socket
            .send(Message::Ping(vec![index as u8].into()))
            .await
            .unwrap();
        assert!(matches!(
            socket.next().await.unwrap().unwrap(),
            Message::Pong(_)
        ));
        assert_eq!(spectrum.frames.receiver_count(), usize::from(enabled));
        spectrum.sample(at + Duration::from_secs(index as u64), &[0.5; 31]);
        if enabled {
            let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_data();
            assert!(matches!(serde_json::from_slice(&message).unwrap(),
                ServerMessage::Spectrum { bands: Some(bands), .. } if bands == [128; 31]));
        }
    }
    socket.close(None).await.unwrap();
    task.await.unwrap();
    assert_eq!(spectrum.frames.receiver_count(), 0);
}

#[tokio::test]
async fn waterfall_uses_fresh_local_audio_and_clears_history_across_discontinuities() {
    use crate::app::{
        control::publish_spectrum,
        state::{AppState, DevicePlaybackRole},
    };
    use std::time::Instant;
    let mut spectrum = Spectrum::default();
    let mut subscription = Some(spectrum.frames.subscribe());
    let mut state = AppState::default();
    state.player.current = Some(crate::app::podcast_fixtures::episode_track(1));
    state.player.playing = true;
    state.player.audio_analysis.spectrum = (0..31).map(|i| f64::from(i) / 30.0).collect();
    let at = Instant::now();
    publish_spectrum(&mut spectrum, &state, Some(at), false, true);
    let Some(ServerMessage::Spectrum {
        epoch,
        sequence: 1,
        bands: Some(first),
    }) = spectrum::next_frame(&mut subscription).await
    else {
        panic!()
    };
    assert_eq!((first[0], first[15], first[30]), (0, 128, 255));
    publish_spectrum(
        &mut spectrum,
        &state,
        Some(at + Duration::from_millis(50)),
        false,
        true,
    );
    assert!(!subscription.as_ref().unwrap().has_changed().unwrap());
    state.player.paused = true;
    publish_spectrum(
        &mut spectrum,
        &state,
        Some(at + Duration::from_secs(1)),
        false,
        false,
    );
    assert!(!subscription.as_ref().unwrap().has_changed().unwrap());
    state.player.paused = false;
    publish_spectrum(
        &mut spectrum,
        &state,
        Some(at + Duration::from_secs(2)),
        false,
        false,
    );
    assert!(!subscription.as_ref().unwrap().has_changed().unwrap());
    state.device_playback.role = DevicePlaybackRole::Control;
    publish_spectrum(&mut spectrum, &state, None, false, true);
    assert!(
        matches!(spectrum::next_frame(&mut subscription).await, Some(ServerMessage::Spectrum { epoch: next, bands: None, .. }) if next != epoch)
    );
    state.device_playback.role = DevicePlaybackRole::Jam;
    publish_spectrum(
        &mut spectrum,
        &state,
        Some(at + Duration::from_secs(3)),
        false,
        true,
    );
    assert!(!subscription.as_ref().unwrap().has_changed().unwrap());
    state.device_playback.jam_host = true;
    publish_spectrum(
        &mut spectrum,
        &state,
        Some(at + Duration::from_secs(4)),
        false,
        true,
    );
    // A slow reader that misses the clear still sees the new epoch on the next sample.
    spectrum.clear();
    publish_spectrum(
        &mut spectrum,
        &state,
        Some(at + Duration::from_secs(5)),
        false,
        true,
    );
    assert!(
        matches!(spectrum::next_frame(&mut subscription).await, Some(ServerMessage::Spectrum { epoch: next, bands: Some(_), .. }) if next == epoch + 2)
    );
    publish_spectrum(&mut spectrum, &state, None, true, true);
    assert!(matches!(
        spectrum::next_frame(&mut subscription).await,
        Some(ServerMessage::Spectrum { bands: None, .. })
    ));
}
