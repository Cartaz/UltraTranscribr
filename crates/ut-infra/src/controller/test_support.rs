//! A controller on temporary directories talking to a scripted `/inference` server.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use ut_core::settings::Settings;

use super::AppController;
use crate::paths::AppPaths;
use crate::whisper::WhisperBackend;

pub struct Fixture {
    pub ctrl: Arc<AppController>,
    pub requests: Arc<Mutex<Vec<String>>>,
    _dir: TempDir,
}

/// Answers each request with the next scripted reply; `None` is an HTTP 500. The last one repeats.
pub async fn fixture(replies: Vec<Option<Value>>) -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&requests);
    let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (seen, replies) = (Arc::clone(&seen), Arc::clone(&replies));
            tokio::spawn(async move {
                let Some(request) = read_request(&mut socket).await else {
                    return;
                };
                seen.lock().unwrap().push(request);
                let reply = {
                    let mut replies = replies.lock().unwrap();
                    if replies.len() > 1 {
                        replies.pop_front().unwrap()
                    } else {
                        replies
                            .front()
                            .cloned()
                            .unwrap_or_else(|| Some(json!({"text": ""})))
                    }
                };
                let (status, body) = match reply {
                    Some(value) => ("200 OK", value.to_string()),
                    None => ("500 Internal Server Error", "{}".to_string()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
            });
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(
        dir.path().join("config"),
        dir.path().join("data"),
        dir.path().join("cache"),
    );
    let backend = WhisperBackend::external(url, Settings::default()).unwrap();
    let ctrl = AppController::with_backend(paths, dir.path().to_path_buf(), backend);
    Fixture {
        ctrl,
        requests,
        _dir: dir,
    }
}

/// The textual part of the multipart body is enough to check prompts and options.
async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut block = vec![0u8; 64 * 1024];
    loop {
        let n = socket.read(&mut block).await.ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&block[..n]);
        let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).to_lowercase();
        let complete = match head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            Some(length) => raw.len() >= head_end + 4 + length,
            None => raw.ends_with(b"0\r\n\r\n"),
        };
        if complete {
            return Some(String::from_utf8_lossy(&raw).into_owned());
        }
    }
}

pub fn text_reply(text: &str) -> Option<Value> {
    Some(json!({ "text": text }))
}

pub fn segments_reply(segments: &[(f64, f64, &str)]) -> Option<Value> {
    let rows: Vec<Value> = segments
        .iter()
        .map(|(start, end, text)| json!({"start": start, "end": end, "text": text}))
        .collect();
    let text: String = segments.iter().map(|s| s.2).collect();
    Some(json!({ "text": text, "segments": rows }))
}

/// A steady tone, loud enough to count as speech.
pub fn tone(seconds: f64) -> Vec<f32> {
    (0..(seconds * 16_000.0) as usize)
        .map(|i| (i as f32 * 0.1).sin() * 0.2)
        .collect()
}
