use crate::config::AppConfig;
use crate::discovery::{
    build_airplay_txt_bytes, build_raop_txt_bytes, AIRPLAY_FEATURES_LO, AIRPLAY_MODEL,
    AIRPLAY_SRCVERS,
};
use crate::protocol::fairplay::FairPlaySession;
use crate::protocol::pairing::PairingState;
use crate::protocol::timing::spawn_timing_server;
use anyhow::{anyhow, Result};
use ed25519_dalek::SigningKey;
use plist::{Dictionary, Value};
use socket2::{SockRef, TcpKeepalive};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{watch, RwLock};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

/// Active stream session parameters negotiated via RTSP `SETUP`.
#[derive(Debug, Clone)]
pub struct StreamKeys {
    pub aes_key: [u8; 16],
    pub aes_iv: [u8; 16],
    pub ecdh_secret: [u8; 32],
    pub stream_connection_id: u64,
}

/// Callback hooks for media streams, isolated by monotonic `session_id` for clean multi-device handoff.
pub trait MediaHooks: Send + Sync + 'static {
    fn on_video_stream(
        &self,
        session_id: u64,
        listener: TcpListener,
        keys: StreamKeys,
        active_session_rx: watch::Receiver<u64>,
    );
    fn on_audio_stream(
        &self,
        session_id: u64,
        socket: UdpSocket,
        ct: u64,
        spf: u64,
        keys: StreamKeys,
    );
    fn on_audio_teardown(&self, session_id: u64);
    fn on_video_teardown(&self, session_id: u64);
    fn on_teardown(&self, session_id: u64);
}

pub struct RtspRequest {
    pub method: String,
    pub uri: String,
    pub protocol: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Configures aggressive TCP Keepalive (`15s` idle, `5s` probe) so static screens never time out on Wi-Fi/NAT.
pub fn configure_tcp_keepalive(stream: &TcpStream) {
    let sock = SockRef::from(stream);
    let ka = TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(5));
    let _ = sock.set_tcp_keepalive(&ka);
}

/// Thread-safe handle allowing the UI to immediately terminate the active AirPlay mirroring session
/// so a different iPhone/iPad can connect cleanly.
#[derive(Clone)]
pub struct RtspControl {
    session_counter: Arc<AtomicU64>,
    active_session_tx: Arc<watch::Sender<u64>>,
    hooks: Arc<dyn MediaHooks>,
}

impl RtspControl {
    pub fn new(hooks: Arc<dyn MediaHooks>) -> Self {
        let (tx, _) = watch::channel::<u64>(0);
        Self {
            session_counter: Arc::new(AtomicU64::new(0)),
            active_session_tx: Arc::new(tx),
            hooks,
        }
    }

    /// Preempts and cleanly tears down any active RTSP + Video + Audio + Timing/Event session.
    pub fn disconnect_active_session(&self) {
        let prev_id = *self.active_session_tx.borrow();
        let next_id = self.session_counter.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.active_session_tx.send(next_id);
        if prev_id > 0 {
            info!(
                session_id = prev_id,
                "Disconnecting active AirPlay session by user request"
            );
            self.hooks.on_teardown(prev_id);
        }
    }
}

/// Runs the AirPlay RTSP/HTTP control server on `0.0.0.0:<rtsp_port>`.
pub async fn run_rtsp_server(
    cfg: Arc<RwLock<AppConfig>>,
    signing_key: SigningKey,
    control: RtspControl,
) -> Result<()> {
    let port = cfg.read().await.rtsp_port;
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    info!(port, "AirPlay RTSP control server listening");

    let session_counter = control.session_counter.clone();
    let active_session_tx = control.active_session_tx.clone();
    let active_session_rx = active_session_tx.subscribe();
    let hooks = control.hooks.clone();

    loop {
        let (stream, peer) = listener.accept().await?;
        let _ = stream.set_nodelay(true);
        configure_tcp_keepalive(&stream);
        info!(%peer, "Incoming AirPlay RTSP connection");

        let cfg = cfg.clone();
        let hooks = hooks.clone();
        let sk = signing_key.clone();
        let counter = session_counter.clone();
        let active_tx = active_session_tx.clone();
        let active_rx = active_session_rx.clone();

        tokio::spawn(async move {
            if let Err(err) =
                handle_connection(stream, cfg, sk, hooks, counter, active_tx, active_rx).await
            {
                warn!(%peer, %err, "RTSP connection ended with error");
            } else {
                info!(%peer, "RTSP connection closed cleanly");
            }
        });
    }
}

struct SessionState {
    session_id: u64,
    pairing: PairingState,
    fairplay: FairPlaySession,
    aes_key: Option<[u8; 16]>,
    aes_iv: Option<[u8; 16]>,
    timing_task: Option<JoinHandle<()>>,
    event_task: Option<JoinHandle<()>>,
    audio_ctrl_task: Option<JoinHandle<()>>,
}

impl Drop for SessionState {
    fn drop(&mut self) {
        if let Some(h) = self.timing_task.take() {
            h.abort();
        }
        if let Some(h) = self.event_task.take() {
            h.abort();
        }
        if let Some(h) = self.audio_ctrl_task.take() {
            h.abort();
        }
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    cfg: Arc<RwLock<AppConfig>>,
    signing_key: SigningKey,
    hooks: Arc<dyn MediaHooks>,
    session_counter: Arc<AtomicU64>,
    active_session_tx: Arc<watch::Sender<u64>>,
    mut active_session_rx: watch::Receiver<u64>,
) -> Result<()> {
    let ed25519_pk = signing_key.verifying_key().to_bytes();
    let mut state = SessionState {
        session_id: 0,
        pairing: PairingState::with_signing_key(signing_key),
        fairplay: FairPlaySession::new(),
        aes_key: None,
        aes_iv: None,
        timing_task: None,
        event_task: None,
        audio_ctrl_task: None,
    };

    let mut session_torn_down = false;
    let mut read_buf = Vec::with_capacity(8192);
    loop {
        // If this connection already established an active streaming session (`session_id > 0`)
        // and a NEWER device connects and claims a higher `session_id`, close this connection
        // cleanly so the previous iPad/iPhone exits Screen Mirroring gracefully!
        let req_opt = if state.session_id > 0 {
            let my_id = state.session_id;
            tokio::select! {
                res = read_rtsp_request(&mut stream, &mut read_buf) => res?,
                _ = wait_for_newer_session(&mut active_session_rx, my_id) => {
                    info!(session_id = my_id, "Closing previous RTSP session (taken over by new device)");
                    break;
                }
            }
        } else {
            read_rtsp_request(&mut stream, &mut read_buf).await?
        };

        let Some(req) = req_opt else {
            break;
        };
        let cseq = req
            .headers
            .get("cseq")
            .cloned()
            .unwrap_or_else(|| "0".to_string());
        info!(
            session_id = state.session_id,
            method = %req.method,
            uri = %req.uri,
            cseq = %cseq,
            body_len = req.body.len(),
            "RTSP request"
        );

        let mut extra_headers: Vec<(&str, &str)> = Vec::new();
        let (status, content_type, body) = match (req.method.as_str(), req.uri.as_str()) {
            ("GET", uri) if uri.starts_with("/info") => {
                let current_cfg = cfg.read().await.clone();
                let plist_bytes = build_info_plist(&current_cfg, &ed25519_pk, &req.body)?;
                ("200 OK", Some("application/x-apple-binary-plist"), plist_bytes)
            }
            ("POST", "/pair-setup") => {
                let pk = state.pairing.handle_pair_setup();
                ("200 OK", Some("application/octet-stream"), pk.to_vec())
            }
            ("POST", "/pair-verify") => {
                let resp = state.pairing.handle_pair_verify(&req.body)?;
                ("200 OK", Some("application/octet-stream"), resp)
            }
            ("POST", "/fp-setup") => {
                let resp = state.fairplay.handle_fp_setup(&req.body)?;
                ("200 OK", Some("application/octet-stream"), resp)
            }
            ("SETUP", _) => {
                let resp = handle_setup(
                    &req.body,
                    &mut state,
                    hooks.as_ref(),
                    &session_counter,
                    &active_session_tx,
                    &active_session_rx,
                )
                .await?;
                ("200 OK", Some("application/x-apple-binary-plist"), resp)
            }
            ("RECORD", _) => {
                extra_headers.push(("Audio-Latency", "0"));
                extra_headers.push(("Audio-Jack-Status", "connected; type=analog"));
                ("200 OK", None, Vec::new())
            }
            ("GET_PARAMETER", _) => {
                let body = b"volume: 0.000000\r\n".to_vec();
                ("200 OK", Some("text/parameters"), body)
            }
            ("SET_PARAMETER", _) | ("FLUSH", _) | ("POST", "/feedback") | ("OPTIONS", _) => {
                ("200 OK", None, Vec::new())
            }
            ("TEARDOWN", _) => {
                let teardown_types = parse_teardown_stream_types(&req.body);
                let is_stream_level = !teardown_types.is_empty();
                info!(
                    session_id = state.session_id,
                    stream_types = ?teardown_types,
                    stream_level = is_stream_level,
                    "Processing RTSP TEARDOWN"
                );

                if is_stream_level {
                    if teardown_types.contains(&96) {
                        if let Some(h) = state.audio_ctrl_task.take() {
                            h.abort();
                        }
                        if state.session_id > 0 {
                            hooks.on_audio_teardown(state.session_id);
                        }
                    }
                    if teardown_types.contains(&110) && state.session_id > 0 {
                        hooks.on_video_teardown(state.session_id);
                    }
                    ("200 OK", None, Vec::new())
                } else {
                    if state.session_id > 0 {
                        hooks.on_teardown(state.session_id);
                        session_torn_down = true;
                    }
                    write_rtsp_response(
                        &mut stream,
                        &req.protocol,
                        "200 OK",
                        &cseq,
                        None,
                        &extra_headers,
                        &[],
                    )
                    .await?;
                    break;
                }
            }
            _ => {
                debug!(method = %req.method, uri = %req.uri, "Unhandled RTSP route, returning 200 OK");
                ("200 OK", None, Vec::new())
            }
        };

        write_rtsp_response(
            &mut stream,
            &req.protocol,
            status,
            &cseq,
            content_type,
            &extra_headers,
            &body,
        )
        .await?;
    }

    if !session_torn_down
        && state.session_id > 0
        && *active_session_rx.borrow() == state.session_id
    {
        hooks.on_teardown(state.session_id);
    }

    Ok(())
}

async fn wait_for_newer_session(rx: &mut watch::Receiver<u64>, my_id: u64) {
    loop {
        if *rx.borrow_and_update() > my_id {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn handle_setup(
    body: &[u8],
    state: &mut SessionState,
    hooks: &dyn MediaHooks,
    session_counter: &AtomicU64,
    active_session_tx: &watch::Sender<u64>,
    active_session_rx: &watch::Receiver<u64>,
) -> Result<Vec<u8>> {
    let val = Value::from_reader(Cursor::new(body))?;
    let dict = val
        .as_dictionary()
        .ok_or_else(|| anyhow!("SETUP plist body is not a dictionary"))?;

    // Case 1: Session-level SETUP containing ekey & eiv -> claim exclusive active `session_id`!
    if let (Some(ekey), Some(eiv)) = (
        dict.get("ekey").and_then(|v| v.as_data()),
        dict.get("eiv").and_then(|v| v.as_data()),
    ) {
        let aes_key = state.fairplay.decrypt_ekey(ekey)?;
        if eiv.len() < 16 {
            return Err(anyhow!("SETUP eiv too short: {} bytes", eiv.len()));
        }
        let mut aes_iv = [0u8; 16];
        aes_iv.copy_from_slice(&eiv[0..16]);
        state.aes_key = Some(aes_key);
        state.aes_iv = Some(aes_iv);

        if state.session_id == 0 {
            let new_id = session_counter.fetch_add(1, Ordering::Relaxed) + 1;
            state.session_id = new_id;
            let _ = active_session_tx.send(new_id);
        }

        let (timing_port, task) = spawn_timing_server().await?;
        if let Some(old) = state.timing_task.replace(task) {
            old.abort();
        }

        let event_listener = TcpListener::bind("0.0.0.0:0").await?;
        let event_port = event_listener.local_addr()?.port();
        let event_handle = tokio::spawn(async move {
            if let Ok((mut ev_stream, ev_peer)) = event_listener.accept().await {
                let _ = ev_stream.set_nodelay(true);
                configure_tcp_keepalive(&ev_stream);
                info!(%ev_peer, event_port, "AirPlay event TCP channel connected");
                let mut buf = [0u8; 2048];
                while let Ok(n) = ev_stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                }
                debug!("AirPlay event TCP channel closed");
            }
        });
        if let Some(old) = state.event_task.replace(event_handle) {
            old.abort();
        }

        info!(
            session_id = state.session_id,
            timing_port,
            event_port,
            "Session SETUP succeeded (FairPlay key decrypted)"
        );

        let mut resp = Dictionary::new();
        resp.insert("eventPort".into(), Value::Integer((event_port as i64).into()));
        resp.insert("timingPort".into(), Value::Integer((timing_port as i64).into()));
        return encode_binary_plist(&Value::Dictionary(resp));
    }

    // Case 2: Stream-level SETUP containing `streams` array (type 110 = video, type 96 = audio)
    if let Some(streams) = dict.get("streams").and_then(|v| v.as_array()) {
        if state.session_id == 0 {
            let new_id = session_counter.fetch_add(1, Ordering::Relaxed) + 1;
            state.session_id = new_id;
            let _ = active_session_tx.send(new_id);
        }

        let mut resp_streams = Vec::new();
        let aes_key = state.aes_key.unwrap_or([0u8; 16]);
        let aes_iv = state.aes_iv.unwrap_or([0u8; 16]);
        let ecdh_secret = state.pairing.shared_secret().unwrap_or([0u8; 32]);

        for item in streams {
            let Some(sdict) = item.as_dictionary() else {
                continue;
            };
            let stream_type = sdict.get("type").and_then(|v| v.as_unsigned_integer()).unwrap_or(0);
            let conn_id = sdict
                .get("streamConnectionID")
                .and_then(|v| {
                    v.as_unsigned_integer()
                        .or_else(|| v.as_signed_integer().map(|i| i as u64))
                })
                .unwrap_or(0);

            let keys = StreamKeys {
                aes_key,
                aes_iv,
                ecdh_secret,
                stream_connection_id: conn_id,
            };

            match stream_type {
                110 => {
                    let listener = TcpListener::bind("0.0.0.0:0").await?;
                    let data_port = listener.local_addr()?.port();
                    hooks.on_video_stream(
                        state.session_id,
                        listener,
                        keys,
                        active_session_rx.clone(),
                    );

                    let mut out = Dictionary::new();
                    out.insert("type".into(), Value::Integer(110.into()));
                    out.insert("dataPort".into(), Value::Integer((data_port as i64).into()));
                    resp_streams.push(Value::Dictionary(out));
                }
                96 => {
                    let data_sock = UdpSocket::bind("0.0.0.0:0").await?;
                    let data_port = data_sock.local_addr()?.port();
                    let ctrl_sock = UdpSocket::bind("0.0.0.0:0").await?;
                    let control_port = ctrl_sock.local_addr()?.port();

                    let ct = sdict.get("ct").and_then(|v| v.as_unsigned_integer()).unwrap_or(8);
                    let spf = sdict.get("spf").and_then(|v| v.as_unsigned_integer()).unwrap_or(480);
                    let audio_fmt = sdict
                        .get("audioFormat")
                        .and_then(|v| v.as_unsigned_integer())
                        .unwrap_or(0);
                    info!(
                        session_id = state.session_id,
                        data_port,
                        control_port,
                        ct,
                        spf,
                        audio_format = format_args!("0x{audio_fmt:X}"),
                        "Audio RTP stream SETUP negotiated"
                    );

                    let ctrl_handle = tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        while ctrl_sock.recv_from(&mut buf).await.is_ok() {}
                    });
                    if let Some(old) = state.audio_ctrl_task.replace(ctrl_handle) {
                        old.abort();
                    }

                    hooks.on_audio_stream(state.session_id, data_sock, ct, spf, keys);

                    let mut out = Dictionary::new();
                    out.insert("type".into(), Value::Integer(96.into()));
                    out.insert("dataPort".into(), Value::Integer((data_port as i64).into()));
                    out.insert("controlPort".into(), Value::Integer((control_port as i64).into()));
                    resp_streams.push(Value::Dictionary(out));
                }
                other => {
                    debug!(stream_type = other, "Ignoring unknown stream type in SETUP");
                }
            }
        }

        let mut resp = Dictionary::new();
        resp.insert("streams".into(), Value::Array(resp_streams));
        return encode_binary_plist(&Value::Dictionary(resp));
    }

    encode_binary_plist(&Value::Dictionary(Dictionary::new()))
}

pub fn build_info_plist(
    cfg: &AppConfig,
    ed25519_pk: &[u8; 32],
    req_body: &[u8],
) -> Result<Vec<u8>> {
    let mut root = Dictionary::new();

    if !req_body.is_empty() {
        if let Ok(val) = Value::from_reader(Cursor::new(req_body)) {
            if let Some(qualifiers) = val
                .as_dictionary()
                .and_then(|d| d.get("qualifier"))
                .and_then(|v| v.as_array())
            {
                for q in qualifiers {
                    if let Some(s) = q.as_string() {
                        if s == "txtAirPlay" {
                            root.insert(
                                "txtAirPlay".into(),
                                Value::Data(build_airplay_txt_bytes(cfg, ed25519_pk)),
                            );
                        } else if s == "txtRAOP" {
                            root.insert(
                                "txtRAOP".into(),
                                Value::Data(build_raop_txt_bytes(ed25519_pk)),
                            );
                        }
                    }
                }
                return encode_binary_plist(&Value::Dictionary(root));
            }
        }
    }

    let (width, height) = cfg.resolution.dimensions();

    let mut display = Dictionary::new();
    display.insert(
        "uuid".into(),
        Value::String("e0ff8a27-6738-3d56-8a16-cc53aacee925".into()),
    );
    display.insert("widthPhysical".into(), Value::Integer(0.into()));
    display.insert("heightPhysical".into(), Value::Integer(0.into()));
    display.insert("width".into(), Value::Integer((width as i64).into()));
    display.insert("height".into(), Value::Integer((height as i64).into()));
    display.insert("widthPixels".into(), Value::Integer((width as i64).into()));
    display.insert("heightPixels".into(), Value::Integer((height as i64).into()));
    display.insert("rotation".into(), Value::Boolean(false));
    display.insert("refreshRate".into(), Value::Real(1.0 / (cfg.max_fps as f64)));
    display.insert("maxFPS".into(), Value::Integer((cfg.max_fps as i64).into()));
    display.insert("overscanned".into(), Value::Boolean(false));
    display.insert("features".into(), Value::Integer(14.into()));

    let make_audio_latency = |t: i64| {
        let mut d = Dictionary::new();
        d.insert("type".into(), Value::Integer(t.into()));
        d.insert("audioType".into(), Value::String("default".into()));
        d.insert("inputLatencyMicros".into(), Value::Integer(0.into()));
        d.insert("outputLatencyMicros".into(), Value::Integer(0.into()));
        Value::Dictionary(d)
    };
    let make_audio_format = |t: i64| {
        let mut d = Dictionary::new();
        d.insert("type".into(), Value::Integer(t.into()));
        d.insert("audioInputFormats".into(), Value::Integer(0x03ff_fffc_i64.into()));
        d.insert("audioOutputFormats".into(), Value::Integer(0x03ff_fffc_i64.into()));
        Value::Dictionary(d)
    };

    root.insert("deviceID".into(), Value::String(cfg.hw_address.clone()));
    root.insert("macAddress".into(), Value::String(cfg.hw_address.clone()));
    root.insert("name".into(), Value::String(cfg.device_name.clone()));
    root.insert("model".into(), Value::String(AIRPLAY_MODEL.into()));
    root.insert("sourceVersion".into(), Value::String(AIRPLAY_SRCVERS.into()));
    root.insert("pi".into(), Value::String(cfg.persistent_id()));
    root.insert("pk".into(), Value::Data(ed25519_pk.to_vec()));
    root.insert("features".into(), Value::Integer((AIRPLAY_FEATURES_LO as i64).into()));
    root.insert("statusFlags".into(), Value::Integer(68.into()));
    root.insert("vv".into(), Value::Integer(2.into()));
    root.insert("initialVolume".into(), Value::Real(0.0));
    root.insert("keepAliveLowPower".into(), Value::Boolean(true));
    root.insert("keepAliveSendStatsAsBody".into(), Value::Boolean(true));
    root.insert(
        "audioLatencies".into(),
        Value::Array(vec![make_audio_latency(100), make_audio_latency(101)]),
    );
    root.insert(
        "audioFormats".into(),
        Value::Array(vec![make_audio_format(100), make_audio_format(101)]),
    );
    root.insert("displays".into(), Value::Array(vec![Value::Dictionary(display)]));

    encode_binary_plist(&Value::Dictionary(root))
}

fn encode_binary_plist(value: &Value) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, value)?;
    Ok(out)
}

async fn read_rtsp_request(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
) -> Result<Option<RtspRequest>> {
    let header_end = loop {
        if let Some(pos) = find_crlf_crlf(buf) {
            break pos;
        }
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header_bytes = buf[..header_end].to_vec();
    buf.drain(..header_end + 4);

    let header_str = String::from_utf8_lossy(&header_bytes);
    let mut lines = header_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| anyhow!("Empty RTSP request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let uri = parts.next().unwrap_or("").to_string();
    let protocol = parts.next().unwrap_or("RTSP/1.0").to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    while buf.len() < content_len {
        let mut chunk = vec![0u8; (content_len - buf.len()).min(8192)];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(anyhow!("Unexpected EOF while reading RTSP body"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }

    let body = buf.drain(..content_len).collect();
    Ok(Some(RtspRequest {
        method,
        uri,
        protocol,
        headers,
        body,
    }))
}

async fn write_rtsp_response(
    stream: &mut TcpStream,
    protocol: &str,
    status: &str,
    cseq: &str,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> Result<()> {
    let mut header = format!(
        "{protocol} {status}\r\nCSeq: {cseq}\r\nServer: AirTunes/{AIRPLAY_SRCVERS}\r\n"
    );
    if let Some(ct) = content_type {
        header.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    for (k, v) in extra_headers {
        header.push_str(&format!("{k}: {v}\r\n"));
    }
    header.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

    stream.write_all(header.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    Ok(())
}

fn find_crlf_crlf(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Extracts stream `type` values (e.g. `96` = audio, `110` = video) from a binary-plist `TEARDOWN` body.
/// Returns an empty vector for session-level teardowns (empty body or no `streams` key).
fn parse_teardown_stream_types(body: &[u8]) -> Vec<u64> {
    if body.is_empty() {
        return Vec::new();
    }
    let Ok(val) = Value::from_reader(Cursor::new(body)) else {
        return Vec::new();
    };
    let Some(streams) = val
        .as_dictionary()
        .and_then(|d| d.get("streams"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    streams
        .iter()
        .filter_map(|item| {
            item.as_dictionary()
                .and_then(|d| d.get("type"))
                .and_then(|v| {
                    v.as_unsigned_integer()
                        .or_else(|| v.as_signed_integer().map(|i| i as u64))
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_plist_contains_configured_resolution() {
        let cfg = AppConfig::default();
        let pk = [0x42u8; 32];
        let bytes = build_info_plist(&cfg, &pk, &[]).unwrap();
        let val = Value::from_reader(Cursor::new(bytes)).unwrap();
        let dict = val.as_dictionary().unwrap();
        assert_eq!(dict.get("name").unwrap().as_string().unwrap(), cfg.device_name);
        let displays = dict.get("displays").unwrap().as_array().unwrap();
        let d0 = displays[0].as_dictionary().unwrap();
        assert_eq!(d0.get("widthPixels").unwrap().as_unsigned_integer().unwrap(), 2420);
        assert_eq!(d0.get("heightPixels").unwrap().as_unsigned_integer().unwrap(), 1668);
    }

    #[test]
    fn high_bit_stream_connection_id_extracts_as_u64() {
        let raw_id: u64 = 15_122_515_959_791_963_862;
        let mut d = Dictionary::new();
        d.insert(
            "streamConnectionID".into(),
            Value::Integer((raw_id as i64).into()),
        );
        let encoded = encode_binary_plist(&Value::Dictionary(d)).unwrap();
        let decoded = Value::from_reader(Cursor::new(encoded)).unwrap();
        let sdict = decoded.as_dictionary().unwrap();
        let parsed = sdict
            .get("streamConnectionID")
            .and_then(|v| {
                v.as_unsigned_integer()
                    .or_else(|| v.as_signed_integer().map(|i| i as u64))
            })
            .unwrap();
        assert_eq!(parsed, raw_id);
    }

    #[test]
    fn parse_teardown_distinguishes_audio_only_vs_session_teardown() {
        assert!(parse_teardown_stream_types(&[]).is_empty());

        let mut s96 = Dictionary::new();
        s96.insert("type".into(), Value::Integer(96.into()));
        let mut root = Dictionary::new();
        root.insert("streams".into(), Value::Array(vec![Value::Dictionary(s96)]));
        let body = encode_binary_plist(&Value::Dictionary(root)).unwrap();
        assert_eq!(parse_teardown_stream_types(&body), vec![96]);

        let mut s110 = Dictionary::new();
        s110.insert("type".into(), Value::Integer(110.into()));
        let mut root2 = Dictionary::new();
        root2.insert("streams".into(), Value::Array(vec![Value::Dictionary(s110)]));
        let body2 = encode_binary_plist(&Value::Dictionary(root2)).unwrap();
        assert_eq!(parse_teardown_stream_types(&body2), vec![110]);
    }
}
