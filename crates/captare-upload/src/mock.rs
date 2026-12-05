//! Tiny HTTP/1.1 server on 127.0.0.1 for end-to-end tests (never talks to the internet).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::thread;

use captare_core::config::{Secrets, UploadSettings};

#[derive(Debug, Clone)]
pub struct Received {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Received {
    pub fn header(&self, n: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    }
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn ok(body: &str) -> Reply {
        Reply { status: 200, headers: vec![], body: body.into() }
    }
    pub fn redirect(status: u16, to: &str) -> Reply {
        Reply { status, headers: vec![("Location".into(), to.into())], body: String::new() }
    }
}

/// Serve `n` requests with `handler`; returns the base URL and a receiver of requests.
pub fn serve(n: usize, handler: impl Fn(&Received) -> Reply + Send + 'static) -> (String, mpsc::Receiver<Received>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for _ in 0..n {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or_default().to_string();
            let path = parts.next().unwrap_or_default().to_string();
            let mut headers = Vec::new();
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            let get = |n: &str| headers.iter().find(|(k, _): &&(String, String)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
            let mut body = Vec::new();
            if let Some(len) = get("content-length") {
                body.resize(len.parse().unwrap(), 0);
                reader.read_exact(&mut body).unwrap();
            } else if get("transfer-encoding").is_some_and(|t| t.contains("chunked")) {
                loop {
                    let mut sz = String::new();
                    reader.read_line(&mut sz).unwrap();
                    let n = usize::from_str_radix(sz.trim(), 16).unwrap();
                    let mut chunk = vec![0; n + 2];
                    reader.read_exact(&mut chunk).unwrap();
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
            }
            let req = Received { method, path, headers, body };
            let reply = handler(&req);
            let _ = tx.send(req);
            let mut out = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n", reply.status, reply.body.len());
            for (k, v) in &reply.headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str("\r\n");
            out.push_str(&reply.body);
            let mut s = stream;
            let _ = s.write_all(out.as_bytes());
            let _ = s.flush();
        }
    });
    (format!("http://{addr}"), rx)
}

pub fn insecure_settings() -> UploadSettings {
    // Real file names, so tests can check them (uploads default to random names).
    UploadSettings { allow_insecure_http: true, timeout_secs: 10, random_file_name: false, ..UploadSettings::default() }
}

pub struct Env {
    pub options: toml::Table,
    pub secrets: Secrets,
    pub settings: UploadSettings,
    pub cancel: AtomicBool,
}

impl Default for Env {
    fn default() -> Self {
        Self::new()
    }
}

impl Env {
    pub fn new() -> Env {
        Env { options: toml::Table::new(), secrets: Secrets::default(), settings: insecure_settings(), cancel: AtomicBool::new(false) }
    }
    pub fn ctx(&self) -> crate::UploadContext<'_> {
        static NOOP: fn(u64, u64) = |_, _| {};
        crate::UploadContext {
            options: &self.options,
            secrets: &self.secrets,
            settings: &self.settings,
            progress: &NOOP,
            cancel: &self.cancel,
            interact: None,
        }
    }
}
