//! `multipart/form-data` encoder (RFC 7578) that streams file parts from disk.

use std::collections::VecDeque;
use std::io::{self, Cursor, Read};
use std::path::PathBuf;
use std::sync::Arc;

use rand::Rng;

#[derive(Clone)]
enum PartBody {
    Bytes(Arc<Vec<u8>>),
    File(PathBuf),
}

#[derive(Clone)]
struct Part {
    name: String,
    filename: Option<String>,
    content_type: Option<String>,
    body: PartBody,
}

#[derive(Clone)]
pub struct Multipart {
    boundary: String,
    parts: Vec<Part>,
}

impl Default for Multipart {
    fn default() -> Self {
        Self::new()
    }
}

/// Escape a value for use inside a quoted `Content-Disposition` parameter, following the
/// HTML living standard's form-data encoding (`"` → `%22`, CR → `%0D`, LF → `%0A`).
pub fn escape_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("%22"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            '\0' => {}
            c => out.push(c),
        }
    }
    out
}

/// Header values must not contain CR/LF (header injection).
fn clean_header(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\r' | '\n' | '\0')).collect()
}

impl Multipart {
    pub fn new() -> Multipart {
        const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut rng = rand::rng();
        let tail: String = (0..32).map(|_| ALNUM[rng.random_range(0..ALNUM.len())] as char).collect();
        Multipart { boundary: format!("----CaptareFormBoundary{tail}"), parts: Vec::new() }
    }

    pub fn boundary(&self) -> &str {
        &self.boundary
    }

    /// Field names, for the log.
    pub(crate) fn names(&self) -> Vec<&str> {
        self.parts.iter().map(|p| p.name.as_str()).collect()
    }

    pub fn content_type(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }

    pub fn text(mut self, name: &str, value: &str) -> Multipart {
        self.parts.push(Part {
            name: name.to_string(),
            filename: None,
            content_type: None,
            body: PartBody::Bytes(Arc::new(value.as_bytes().to_vec())),
        });
        self
    }

    pub fn bytes(mut self, name: &str, filename: &str, mime: &str, data: Arc<Vec<u8>>) -> Multipart {
        self.parts.push(Part {
            name: name.to_string(),
            filename: Some(filename.to_string()),
            content_type: Some(mime.to_string()),
            body: PartBody::Bytes(data),
        });
        self
    }

    pub fn file(mut self, name: &str, filename: &str, mime: &str, path: PathBuf) -> Multipart {
        self.parts.push(Part {
            name: name.to_string(),
            filename: Some(filename.to_string()),
            content_type: Some(mime.to_string()),
            body: PartBody::File(path),
        });
        self
    }

    /// Add the payload of an [`crate::UploadData`] as a file part.
    pub fn data(self, name: &str, data: &crate::UploadData) -> Multipart {
        match data {
            crate::UploadData::File { path, name: fname, mime } => self.file(name, fname, mime, path.clone()),
            crate::UploadData::Bytes { data, name: fname, mime } => self.bytes(name, fname, mime, data.clone()),
            crate::UploadData::Text { text, name: fname } => {
                self.bytes(name, fname, "text/plain; charset=utf-8", Arc::new(text.as_bytes().to_vec()))
            }
            crate::UploadData::Url(u) => self.text(name, u),
        }
    }

    fn part_header(&self, p: &Part) -> String {
        let mut h = format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"", self.boundary, escape_param(&p.name));
        if let Some(f) = &p.filename {
            h.push_str(&format!("; filename=\"{}\"", escape_param(f)));
        }
        h.push_str("\r\n");
        if let Some(ct) = &p.content_type {
            h.push_str(&format!("Content-Type: {}\r\n", clean_header(ct)));
        }
        h.push_str("\r\n");
        h
    }

    fn closing(&self) -> String {
        format!("--{}--\r\n", self.boundary)
    }

    pub fn content_length(&self) -> io::Result<u64> {
        let mut n = 0u64;
        for p in &self.parts {
            n += self.part_header(p).len() as u64;
            n += match &p.body {
                PartBody::Bytes(b) => b.len() as u64,
                PartBody::File(path) => std::fs::metadata(path)?.len(),
            };
            n += 2;
        }
        Ok(n + self.closing().len() as u64)
    }

    /// A reader producing the encoded body. Files are opened now and streamed lazily;
    /// each file contributes exactly the length reported by [`Self::content_length`].
    pub fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        let mut q: VecDeque<Box<dyn Read + Send>> = VecDeque::new();
        for p in &self.parts {
            q.push_back(Box::new(Cursor::new(self.part_header(p).into_bytes())));
            match &p.body {
                PartBody::Bytes(b) => q.push_back(Box::new(Cursor::new(ArcBytes(b.clone())))),
                PartBody::File(path) => {
                    let f = std::fs::File::open(path)?;
                    let len = f.metadata()?.len();
                    q.push_back(Box::new(ExactReader { inner: f.take(len), remaining: len }));
                }
            }
            q.push_back(Box::new(Cursor::new(b"\r\n".to_vec())));
        }
        q.push_back(Box::new(Cursor::new(self.closing().into_bytes())));
        Ok(Box::new(Chain { q }))
    }

    /// Encode fully into memory (small bodies, tests).
    pub fn to_vec(&self) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        self.reader()?.read_to_end(&mut v)?;
        Ok(v)
    }
}

struct ArcBytes(Arc<Vec<u8>>);
impl AsRef<[u8]> for ArcBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

struct Chain {
    q: VecDeque<Box<dyn Read + Send>>,
}

impl Read for Chain {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(front) = self.q.front_mut() {
            let n = front.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            self.q.pop_front();
        }
        Ok(0)
    }
}

/// Errors if the file shrinks while being uploaded (Content-Length would be wrong).
struct ExactReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for ExactReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let n = self.inner.read(buf)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "file changed during upload"));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

/// Minimal multipart parser, used by tests and the mock server.
#[cfg(test)]
pub type ParsedPart = (String, Option<String>, Option<String>, Vec<u8>);

#[cfg(test)]
pub fn parse(body: &[u8], boundary: &str) -> Vec<ParsedPart> {
    let delim = format!("--{boundary}");
    let s = body;
    let mut out = Vec::new();
    let find = |hay: &[u8], needle: &[u8], from: usize| -> Option<usize> {
        hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
    };
    let mut pos = find(s, delim.as_bytes(), 0).unwrap() + delim.len();
    loop {
        if s[pos..].starts_with(b"--") {
            break;
        }
        pos += 2; // CRLF
        let hdr_end = find(s, b"\r\n\r\n", pos).unwrap();
        let headers = String::from_utf8_lossy(&s[pos..hdr_end]).to_string();
        let data_start = hdr_end + 4;
        let next = find(s, format!("\r\n{delim}").as_bytes(), data_start).unwrap();
        let data = s[data_start..next].to_vec();
        let mut name = String::new();
        let mut filename = None;
        let mut ct = None;
        for line in headers.split("\r\n") {
            if let Some(rest) = line.strip_prefix("Content-Disposition: form-data; ") {
                for kv in rest.split("; ") {
                    if let Some(v) = kv.strip_prefix("name=") {
                        name = v.trim_matches('"').to_string();
                    } else if let Some(v) = kv.strip_prefix("filename=") {
                        filename = Some(v.trim_matches('"').to_string());
                    }
                }
            } else if let Some(v) = line.strip_prefix("Content-Type: ") {
                ct = Some(v.to_string());
            }
        }
        out.push((name, filename, ct, data));
        pos = next + 2 + delim.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn round_trip() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        f.write_all(&payload).unwrap();
        let m = Multipart::new()
            .text("reqtype", "fileupload")
            .text("evil\"name\r\nX-Injected: 1", "v")
            .file("fileToUpload", "shot \"1\".png", "image/png", f.path().to_path_buf())
            .bytes("b", "b.txt", "text/plain\r\nX: y", Arc::new(b"hello".to_vec()));
        let body = m.to_vec().unwrap();
        assert_eq!(body.len() as u64, m.content_length().unwrap());
        let parts = parse(&body, m.boundary());
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0].0, "reqtype");
        assert_eq!(parts[0].3, b"fileupload");
        assert_eq!(parts[1].0, "evil%22name%0D%0AX-Injected: 1");
        assert_eq!(parts[2].1.as_deref(), Some("shot %221%22.png"));
        assert_eq!(parts[2].2.as_deref(), Some("image/png"));
        assert_eq!(parts[2].3, payload);
        assert_eq!(parts[3].2.as_deref(), Some("text/plainX: y"));
        assert!(!String::from_utf8_lossy(&body).contains("\r\nX-Injected"));
    }
}
