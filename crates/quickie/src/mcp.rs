//! `quickie mcp`: a Model Context Protocol server on stdin/stdout, so AI agents
//! (Claude Code, Claude Desktop, …) can discover devices, send and receive.
//!
//! Hand-rolled: newline-delimited JSON-RPC 2.0. Only protocol JSON goes to
//! stdout; logging goes to stderr.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use quickie_core::{
    CancellationToken, Device, Discovery, DiscoveryEvent, Payload, ReceiveEvent, ReceiverOptions,
    SendEvent, TextKind,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use crate::settings::Settings;

const SUPPORTED_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const INSTRUCTIONS: &str = "Quickie sends and receives files, text and links with nearby Quick Share devices \
(Android phones, Windows/ChromeOS/Linux PCs) on the same network. Use discover_devices to see who is ready to \
receive, send to deliver something, and receive to wait for one incoming share. receive rejects by default and \
reports what was offered, so you can ask the user before calling it again with accept=true.";

/// Run the server until stdin closes.
pub async fn serve(settings: Settings) -> Result<()> {
    let settings = Arc::new(settings);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = out_rx.recv().await {
            let mut line = serde_json::to_string(&msg).expect("serializable");
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    let in_flight: Arc<Mutex<HashMap<String, CancellationToken>>> = Arc::default();
    let mut tasks = JoinSet::new();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = out_tx.send(error_response(
                    Value::Null,
                    -32700,
                    &format!("parse error: {e}"),
                ));
                continue;
            }
        };
        let Some(obj) = msg.as_object() else {
            let _ = out_tx.send(error_response(Value::Null, -32600, "invalid request"));
            continue;
        };
        let Some(method) = obj.get("method").and_then(Value::as_str).map(str::to_owned) else {
            continue; // a response to something we never sent; ignore
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = obj.get("id").cloned() else {
            // Notification: never answered.
            if method == "notifications/cancelled"
                && let Some(req) = params.get("requestId")
                && let Some(token) = in_flight.lock().unwrap().get(&req.to_string())
            {
                token.cancel();
            }
            continue;
        };

        let reply = |result: Result<Value, (i64, String)>| match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => error_response(id.clone(), code, &message),
        };
        match method.as_str() {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let version = SUPPORTED_VERSIONS
                    .iter()
                    .copied()
                    .find(|v| *v == requested)
                    .unwrap_or(SUPPORTED_VERSIONS[0]);
                let _ = out_tx.send(reply(Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "quickie", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS,
                }))));
            }
            "ping" => {
                let _ = out_tx.send(reply(Ok(json!({}))));
            }
            "tools/list" => {
                let _ = out_tx.send(reply(Ok(json!({"tools": tool_list()}))));
            }
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !TOOL_NAMES.contains(&name.as_str()) {
                    let _ = out_tx.send(reply(Err((-32602, format!("unknown tool: {name:?}")))));
                    continue;
                }
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let key = id.to_string();
                let token = CancellationToken::new();
                in_flight.lock().unwrap().insert(key.clone(), token.clone());
                let (settings, out_tx, in_flight) =
                    (settings.clone(), out_tx.clone(), in_flight.clone());
                tasks.spawn(async move {
                    let result = match call_tool(&name, &args, &settings, token.clone()).await {
                        Ok(v) => tool_result(v, false),
                        Err(e) => tool_result(Value::String(format!("{e:#}")), true),
                    };
                    in_flight.lock().unwrap().remove(&key);
                    // A cancelled request gets no response.
                    if !token.is_cancelled() {
                        let _ = out_tx.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                    }
                });
            }
            other => {
                let _ = out_tx.send(reply(Err((-32601, format!("method not found: {other}")))));
            }
        }
    }
    // stdin closed: let running tool calls finish, then flush and exit.
    while tasks.join_next().await.is_some() {}
    drop(out_tx);
    let _ = writer.await;
    Ok(())
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Wrap a tool's output as a `CallToolResult`. Strings are sent as-is, other
/// values as pretty JSON text.
fn tool_result(value: Value, is_error: bool) -> Value {
    let text = match value {
        Value::String(s) => s,
        v => serde_json::to_string_pretty(&v).expect("serializable"),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

const TOOL_NAMES: [&str; 4] = ["discover_devices", "send", "receive", "get_settings"];

fn tool_list() -> Value {
    json!([
        {
            "name": "discover_devices",
            "title": "Discover nearby devices",
            "description": "List nearby Quick Share devices that are ready to receive (on Android: Quick Share open, \
                visibility set to Everyone). Returns name, type, endpoint id and addresses.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timeout_secs": {"type": "number", "description": "How long to listen, in seconds (default 4).", "minimum": 0}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": true}
        },
        {
            "name": "send",
            "title": "Send with Quick Share",
            "description": "Send files/folders, text or a link to a nearby device. Give exactly one of files, text or \
                url. Pick the target with device (name substring or endpoint id; optional if only one device is \
                visible) or address (ip:port, skips discovery). The receiver has to accept on their screen.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "device": {"type": "string", "description": "Case-insensitive substring of the device name, or its endpoint id."},
                    "address": {"type": "string", "description": "Connect directly to ip:port instead of discovering."},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "Files or folders to send (absolute, or relative to the server's working directory)."},
                    "text": {"type": "string", "description": "Text to send."},
                    "url": {"type": "string", "description": "Link to send."},
                    "timeout_secs": {"type": "number", "description": "How long to look for the device, in seconds (default 10).", "minimum": 0}
                }
            },
            "annotations": {"destructiveHint": false, "openWorldHint": true}
        },
        {
            "name": "receive",
            "title": "Receive one share",
            "description": "Become visible to nearby devices and wait for ONE incoming share. With accept=false (the \
                default) the share is declined and what was offered (sender, files, text) is returned, so you can \
                ask the user; call again with accept=true and have them resend. With accept=true it is saved and the \
                saved paths or received text are returned. Stops being visible afterwards.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timeout_secs": {"type": "number", "description": "How long to wait for a share, in seconds (default 60).", "minimum": 0},
                    "accept": {"type": "boolean", "description": "Accept and save the share (default false: decline and report it).", "default": false},
                    "download_dir": {"type": "string", "description": "Where to save files (default: the configured download folder)."}
                }
            },
            "annotations": {"openWorldHint": true}
        },
        {
            "name": "get_settings",
            "title": "Quickie settings",
            "description": "Show Quickie's settings: device name, endpoint id, download folder, port, auto-accept.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }
    ])
}

async fn call_tool(
    name: &str,
    args: &Value,
    settings: &Settings,
    cancel: CancellationToken,
) -> Result<Value> {
    if !args.is_object() {
        bail!("arguments must be an object");
    }
    match name {
        "discover_devices" => {
            let wait = secs(args, "timeout_secs", 4.0)?;
            let devices = discover(settings, wait, None, &cancel).await?;
            Ok(json!({"devices": devices.iter().map(device_json).collect::<Vec<_>>()}))
        }
        "send" => send(args, settings, cancel).await,
        "receive" => receive(args, settings, cancel).await,
        "get_settings" => {
            let mut v = serde_json::to_value(settings)?;
            if let Some(p) = Settings::path() {
                v["settings_file"] = p.display().to_string().into();
            }
            Ok(v)
        }
        _ => unreachable!("checked against TOOL_NAMES"),
    }
}

fn secs(args: &Value, key: &str, default: f64) -> Result<Duration> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Duration::from_secs_f64(default)),
        Some(v) => {
            let n = v
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0 && *n <= 86_400.0);
            n.map(Duration::from_secs_f64)
                .ok_or_else(|| anyhow!("{key} must be a number of seconds (0–86400)"))
        }
    }
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => bail!("{key} must be a string"),
    }
}

fn device_json(d: &Device) -> Value {
    json!({
        "name": d.name,
        "type": d.device_type.label(),
        "endpoint_id": d.endpoint_id,
        "addresses": d.socket_addrs().iter().map(|a| a.to_string()).collect::<Vec<_>>(),
    })
}

/// Collect devices for up to `wait`. With `target`, return as soon as a match
/// (plus its remaining address records) has arrived.
async fn discover(
    settings: &Settings,
    wait: Duration,
    target: Option<&str>,
    cancel: &CancellationToken,
) -> Result<Vec<Device>> {
    let mut discovery = Discovery::start(Some(settings.endpoint_id.clone()))?;
    let wake = CancellationToken::new();
    quickie_core::spawn_ble_wakeup(wake.clone());
    let _stop_wake = wake.drop_guard();

    let deadline = Instant::now() + wait;
    let mut found: Vec<Device> = Vec::new();
    let mut grace: Option<Instant> = None;
    loop {
        let until = grace.map_or(deadline, |g| g.min(deadline));
        let ev = tokio::select! {
            _ = cancel.cancelled() => bail!("cancelled"),
            ev = timeout_at(until, discovery.next()) => ev,
        };
        match ev {
            Ok(Some(DiscoveryEvent::Found(d))) => {
                if target.is_some_and(|q| crate::cli::matches(&d, q)) {
                    grace.get_or_insert(Instant::now() + Duration::from_millis(600));
                }
                match found.iter_mut().find(|x| x.endpoint_id == d.endpoint_id) {
                    Some(x) => *x = d,
                    None => found.push(d),
                }
            }
            Ok(Some(DiscoveryEvent::Lost { endpoint_id })) => {
                found.retain(|d| d.endpoint_id != endpoint_id)
            }
            Ok(None) | Err(_) => break,
        }
    }
    Ok(found)
}

fn send_payload(args: &Value) -> Result<Payload> {
    let text = opt_str(args, "text")?;
    let url = opt_str(args, "url")?;
    let files = match args.get("files") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(
            a.iter()
                .map(|v| {
                    v.as_str()
                        .map(PathBuf::from)
                        .ok_or_else(|| anyhow!("files must be an array of strings"))
                })
                .collect::<Result<Vec<_>>>()?,
        ),
        Some(_) => bail!("files must be an array of strings"),
    };
    match (files, text, url) {
        (Some(files), None, None) => {
            if files.is_empty() {
                bail!("files is empty");
            }
            let cwd = std::env::current_dir().context("reading the working directory")?;
            let files: Vec<PathBuf> = files
                .into_iter()
                .map(|p| if p.is_absolute() { p } else { cwd.join(p) })
                .collect();
            for p in &files {
                if !p.exists() {
                    bail!("{} does not exist", p.display());
                }
            }
            Ok(Payload::Files(files))
        }
        (None, Some(t), None) => Ok(Payload::Text(t.to_owned())),
        (None, None, Some(u)) => Ok(Payload::Url(u.to_owned())),
        (None, None, None) => bail!("nothing to send: give files, text or url"),
        _ => bail!("give exactly one of files, text or url"),
    }
}

async fn send(args: &Value, settings: &Settings, cancel: CancellationToken) -> Result<Value> {
    let payload = send_payload(args)?;
    let device_query = opt_str(args, "device")?;
    let address = opt_str(args, "address")?
        .map(|a| {
            a.parse::<SocketAddr>()
                .map_err(|_| anyhow!("address must look like 192.168.1.20:40123, got {a:?}"))
        })
        .transpose()?;
    if device_query.is_some() && address.is_some() {
        bail!("give either device or address, not both");
    }
    let wait = secs(args, "timeout_secs", 10.0)?;
    let local = settings.local_device();

    let mut sent = 0u64;
    let mut total = 0u64;
    let mut pin = None;
    let on_event = |e: SendEvent| match e {
        SendEvent::Connected { pin: p } => pin = Some(p),
        SendEvent::Progress { sent: s, total: t } => (sent, total) = (s, t),
        _ => {}
    };
    let (target, result) = if let Some(addr) = address {
        (
            json!({"address": addr.to_string()}),
            quickie_core::send_to(&local, addr, payload, cancel, on_event).await,
        )
    } else {
        let mut devices = discover(settings, wait, device_query, &cancel).await?;
        let device = match device_query {
            Some(q) => devices
                .into_iter()
                .find(|d| crate::cli::matches(d, q))
                .ok_or_else(|| {
                    anyhow!(
                        "no device matching {q:?} found within {:.0}s",
                        wait.as_secs_f64()
                    )
                })?,
            None => match devices.len() {
                0 => bail!(
                    "no devices found within {:.0}s. The receiver must be on the same network with Quick Share \
                     visibility set to Everyone.",
                    wait.as_secs_f64()
                ),
                1 => devices.remove(0),
                _ => bail!(
                    "several devices found; pick one with device: {}",
                    devices
                        .iter()
                        .map(|d| format!("{:?} ({})", d.name, d.endpoint_id))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            },
        };
        tracing::info!("sending to {}", device.name);
        (
            device_json(&device),
            quickie_core::send_to_device(&local, &device, payload, cancel, on_event).await,
        )
    };
    match result {
        Ok(()) => Ok(
            json!({"status": "sent", "to": target, "bytes_sent": sent, "bytes_total": total, "pin": pin}),
        ),
        Err(quickie_core::Error::Rejected(reason)) => Ok(json!({
            "status": "rejected", "reason": reason.to_string(), "to": target, "bytes_sent": 0,
        })),
        Err(e) => Err(anyhow!(e).context("sending failed")),
    }
}

fn text_kind(k: TextKind) -> &'static str {
    match k {
        TextKind::Text => "text",
        TextKind::Url => "url",
        TextKind::Address => "address",
        TextKind::PhoneNumber => "phone_number",
    }
}

async fn receive(args: &Value, settings: &Settings, cancel: CancellationToken) -> Result<Value> {
    let wait = secs(args, "timeout_secs", 60.0)?;
    let accept = match args.get("accept") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => bail!("accept must be true or false"),
    };
    let dir = match opt_str(args, "download_dir")? {
        Some(d) => {
            let d = PathBuf::from(d);
            if d.is_absolute() {
                d
            } else {
                std::env::current_dir()?.join(d)
            }
        }
        None => settings.download_dir.clone(),
    };
    if accept {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    let stop = cancel.child_token();
    let opts = ReceiverOptions {
        local: settings.local_device(),
        download_dir: dir.clone(),
        port: settings.port,
    };
    let server = tokio::spawn(quickie_core::run_receiver(opts, tx, stop.clone()));
    let result = receive_one(&mut rx, wait, accept, settings, &dir, &cancel).await;
    // Stop advertising and listening.
    stop.cancel();
    let served = server.await.context("receiver task")?;
    match (result, served) {
        (Ok(v), _) => Ok(v),
        // The listener failing (e.g. port in use) explains an early channel close best.
        (Err(_), Err(e)) => Err(anyhow!(e).context("could not start receiving")),
        (Err(e), Ok(())) => Err(e),
    }
}

async fn receive_one(
    rx: &mut mpsc::UnboundedReceiver<ReceiveEvent>,
    wait: Duration,
    accept: bool,
    settings: &Settings,
    dir: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<Value> {
    let deadline = Instant::now() + wait;
    let mut port = None;
    let req = loop {
        let ev = tokio::select! {
            _ = cancel.cancelled() => bail!("cancelled"),
            ev = timeout_at(deadline, rx.recv()) => ev,
        };
        match ev {
            Ok(Some(ReceiveEvent::Listening { port: p })) => {
                tracing::info!("visible as {:?} on port {p}", settings.device_name);
                port = Some(p);
            }
            Ok(Some(ReceiveEvent::Request(req))) => break req,
            Ok(Some(_)) => {}
            Ok(None) => bail!("the receiver stopped unexpectedly"),
            Err(_) => {
                return Ok(json!({
                    "status": "timeout",
                    "message": format!("nothing was shared with {:?} within {:.0}s", settings.device_name, wait.as_secs_f64()),
                    "port": port,
                }));
            }
        }
    };
    let offer = json!({
        "sender": req.sender,
        "sender_type": req.device_type.label(),
        "pin": req.pin,
        "summary": req.summary(),
        "total_size": req.total_size,
        "files": req.files.iter().map(|f| json!({"name": f.name, "size": f.size, "mime_type": f.mime_type})).collect::<Vec<_>>(),
        "text": req.text.as_ref().map(|(k, title)| json!({"kind": text_kind(*k), "title": title})),
    });
    if !accept {
        req.reject();
        // Give the connection a moment to deliver the rejection before shutting down.
        tokio::time::sleep(Duration::from_millis(500)).await;
        return Ok(json!({
            "status": "declined",
            "message": "Declined automatically. Ask the user; to take it, call receive with accept=true and have the sender share again.",
            "offer": offer,
        }));
    }
    req.accept();
    let id = req.id;
    loop {
        let ev = tokio::select! {
            _ = cancel.cancelled() => bail!("cancelled"),
            ev = rx.recv() => ev,
        };
        match ev {
            Some(ReceiveEvent::Completed { id: i, files, text }) if i == id => {
                return Ok(json!({
                    "status": "received",
                    "offer": offer,
                    "download_dir": dir.display().to_string(),
                    "saved_files": files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>(),
                    "text": text.map(|t| json!({"kind": text_kind(t.kind), "content": t.content})),
                }));
            }
            Some(ReceiveEvent::Failed { id: i, error }) if i == id => {
                bail!("transfer from {} failed: {error}", req.sender)
            }
            // Anyone else trying at the same time is turned away.
            Some(ReceiveEvent::Request(other)) => other.reject(),
            Some(_) => {}
            None => bail!("the receiver stopped unexpectedly"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_validation() {
        assert!(send_payload(&json!({})).is_err());
        assert!(send_payload(&json!({"text": "a", "url": "b"})).is_err());
        assert!(
            matches!(send_payload(&json!({"text": "hi"})).unwrap(), Payload::Text(t) if t == "hi")
        );
        assert!(matches!(
            send_payload(&json!({"url": "https://x"})).unwrap(),
            Payload::Url(_)
        ));
        let err = send_payload(&json!({"files": ["/definitely/not/here"]})).unwrap_err();
        assert!(err.to_string().contains("does not exist"));
        let cargo = send_payload(&json!({"files": ["Cargo.toml"]})).unwrap();
        assert!(matches!(cargo, Payload::Files(f) if f[0].is_absolute()));
    }

    #[test]
    fn tools_have_schemas() {
        let tools = tool_list();
        let names: Vec<&str> = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, TOOL_NAMES);
        for t in tools.as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn timeout_parsing() {
        assert_eq!(secs(&json!({}), "t", 4.0).unwrap(), Duration::from_secs(4));
        assert_eq!(
            secs(&json!({"t": 1.5}), "t", 4.0).unwrap(),
            Duration::from_millis(1500)
        );
        assert!(secs(&json!({"t": -1}), "t", 4.0).is_err());
        assert!(secs(&json!({"t": "x"}), "t", 4.0).is_err());
    }
}
