//! Opt-in loopback transport for Vite. Commands reuse the desktop handlers;
//! the browser never receives the local bridge credential or launches a worker.
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::Mutex,
    time::Duration,
};
use tauri::AppHandle;

static STARTED: Mutex<bool> = Mutex::new(false);

pub fn start(app: AppHandle, root: &Path) -> anyhow::Result<()> {
    let mut started = STARTED.lock().unwrap();
    if *started {
        return Ok(());
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let token = rand::random::<[u8; 32]>()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    archiver_engine::db::atomic_write_text(
        &root.join("control/browser-dev.json"),
        &json!({ "port": address.port(), "token": token, "pid": std::process::id() }).to_string(),
    )?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let app = app.clone();
            let token = token.clone();
            let host = address.to_string();
            std::thread::spawn(move || serve(stream, app, &host, &token));
        }
    });
    *started = true;
    Ok(())
}

fn request(stream: &TcpStream, host: &str, token: &str) -> Result<Value, String> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut header = Vec::new();
    // Bound headers even if a client never sends a newline.
    while header.len() < 32768 {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).map_err(|e| e.to_string())?;
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if !header.ends_with(b"\r\n\r\n") {
        return Err("Headers too large".into());
    }
    let header = String::from_utf8(header).map_err(|e| e.to_string())?;
    let mut lines = header.lines();
    if lines.next() != Some("POST /invoke HTTP/1.1") {
        return Err("Unknown bridge route".into());
    }
    let headers: HashMap<_, _> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim()))
        .collect();
    if headers.get("host") != Some(&host)
        || headers.get("x-tta-dev-token") != Some(&token)
        || headers.contains_key("origin")
    {
        return Err("Unauthorized bridge request".into());
    }
    if headers
        .get("content-type")
        .is_none_or(|v| !v.starts_with("application/json"))
    {
        return Err("JSON required".into());
    }
    let length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|length| *length <= 2 * 1024 * 1024)
        .ok_or("Invalid body length")?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).map_err(|e| e.to_string())?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

fn serve(mut stream: TcpStream, app: AppHandle, host: &str, token: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let result = request(&stream, host, token).and_then(|request| {
        tauri::async_runtime::block_on(crate::desktop::browser_invoke(app, request))
    });
    let (status, value) = match result {
        Ok(value) => ("200 OK", value),
        Err(error) => ("400 Bad Request", json!({ "error": error })),
    };
    let body = value.to_string();
    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}", body.len());
}

pub fn arg<T: serde::de::DeserializeOwned>(args: &Value, name: &str) -> Result<T, String> {
    serde_json::from_value(args[name].clone()).map_err(|_| format!("Invalid {name}"))
}
