//! A tiny HTTP server that answers each connection with the next scripted reply.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: String,
    /// Sent one by one, with a pause in between.
    pub body: Vec<Vec<u8>>,
    silent: bool,
}

impl Reply {
    pub fn new(status: u16, content_type: &str, body: Vec<Vec<u8>>) -> Self {
        Reply { status, headers: format!("content-type: {content_type}\r\n"), body, silent: false }
    }

    pub fn json(status: u16, body: &str) -> Self {
        Reply::new(status, "application/json", vec![body.into()])
    }

    pub fn redirect(status: u16, to: &str) -> Self {
        Reply { status, headers: format!("location: {to}\r\n"), body: vec![], silent: false }
    }

    /// Accepts the request and never answers.
    pub fn silent() -> Self {
        Reply { status: 0, headers: String::new(), body: vec![], silent: true }
    }
}

pub fn sse(data: &[&str]) -> Reply {
    Reply::new(200, "text/event-stream", vec![data.iter().map(|d| format!("data: {d}\n\n")).collect::<String>().into_bytes()])
}

#[derive(Clone)]
pub struct Received {
    pub head: String,
    pub body: Vec<u8>,
}

impl Received {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

pub struct Server {
    pub url: String,
    requests: Arc<Mutex<Vec<Received>>>,
}

impl Server {
    pub fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((stream, _)) = listener.accept() else { return };
                let _ = answer(stream, &reply, &seen);
            }
        });
        Server { url, requests }
    }

    pub fn request(&self, ix: usize) -> Received {
        self.requests.lock().unwrap()[ix].clone()
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn answer(mut s: TcpStream, reply: &Reply, seen: &Mutex<Vec<Received>>) -> std::io::Result<()> {
    let mut data = Vec::new();
    let mut buf = [0; 16 * 1024];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        match s.read(&mut buf)? {
            0 => return Ok(()),
            n => data.extend_from_slice(&buf[..n]),
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
    while data.len() < head_end + len {
        match s.read(&mut buf)? {
            0 => return Ok(()),
            n => data.extend_from_slice(&buf[..n]),
        }
    }
    seen.lock().unwrap().push(Received { head, body: data[head_end..].to_vec() });
    if reply.silent {
        std::thread::sleep(Duration::from_secs(20));
        return Ok(());
    }
    s.set_nodelay(true)?;
    let end = if reply.body.is_empty() { "content-length: 0\r\n" } else { "" };
    write!(s, "HTTP/1.1 {} X\r\n{}{end}connection: close\r\n\r\n", reply.status, reply.headers)?;
    for part in &reply.body {
        s.write_all(part)?;
        s.flush()?;
        std::thread::sleep(Duration::from_millis(if reply.body.len() > 1 { 30 } else { 0 }));
    }
    Ok(())
}
