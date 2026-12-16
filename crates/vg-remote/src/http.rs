//! Just-enough HTTP/1.1: keep-alive (requests one after another on a connection, no pipelining needed), only
//! understands Content-Length; no chunked uploads.
//!
//! Requests are read in two steps: [`read_head`], then either [`read_body`] (small bodies, capped at [`MAX_BODY`]) or a
//! streamed [`Body`] for file uploads. Responses are a head ([`respond_head`]) followed by a body the caller writes, so
//! downloads stream from disk too.

use std::io::{self, Read, Write};

const MAX_HEAD: usize = 16 * 1024;
/// Largest body read into memory (every endpoint except uploads)
pub const MAX_BODY: u64 = 256 * 1024;

pub struct Request {
    pub method: String,
    pub path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Content-Length (the body itself is read by [`read_body`] or streamed through [`Body`])
    pub content_length: u64,
    /// HTTP/1.1 without `Connection: close`: the browser may send another request on this connection
    pub keep_alive: bool,
}

impl Request {
    pub fn query(&self, key: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Header names are case-insensitive
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
    }
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Read one request with its (small) body. `buf` carries bytes read past the end of this request over to the next one on
/// the same connection (start with an empty Vec). A connection closed before any byte of a request is `UnexpectedEof`
pub fn read_request(stream: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<Request> {
    let mut req = read_head(stream, buf)?;
    read_body(stream, buf, &mut req)?;
    Ok(req)
}

/// Read the body into memory; refuses bodies over [`MAX_BODY`]
pub fn read_body(stream: &mut impl Read, buf: &mut Vec<u8>, req: &mut Request) -> io::Result<()> {
    if req.content_length > MAX_BODY {
        return Err(bad("body too large"));
    }
    let len = req.content_length as usize;
    let mut chunk = [0u8; 4096];
    while buf.len() < len {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(bad("body truncated"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    req.body = buf[..len].to_vec();
    buf.drain(..len);
    Ok(())
}

/// A request body read as a stream: the bytes already in `buf` first, then the connection, never past Content-Length.
/// Read it to the end before the next request on the connection
pub struct Body<'a, S> {
    stream: &'a mut S,
    buf: &'a mut Vec<u8>,
    left: u64,
}

impl<'a, S: Read> Body<'a, S> {
    pub fn new(stream: &'a mut S, buf: &'a mut Vec<u8>, len: u64) -> Body<'a, S> {
        Body { stream, buf, left: len }
    }

    /// Fill `out` as far as the body goes (fewer bytes only at its end); a connection closed early is an error
    pub fn read_full(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut got = 0;
        while got < out.len() {
            match self.read(&mut out[got..])? {
                0 => break,
                n => got += n,
            }
        }
        Ok(got)
    }
}

impl<S: Read> Read for Body<'_, S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 || out.is_empty() {
            return Ok(0);
        }
        let want = out.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = if !self.buf.is_empty() {
            let n = want.min(self.buf.len());
            out[..n].copy_from_slice(&self.buf[..n]);
            self.buf.drain(..n);
            n
        } else {
            let n = self.stream.read(&mut out[..want])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "body truncated"));
            }
            n
        };
        self.left -= n as u64;
        Ok(n)
    }
}

/// Read the request line and headers (not the body)
pub fn read_head(stream: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<Request> {
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = find(buf, b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(bad("header too large"));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(if buf.is_empty() { io::ErrorKind::UnexpectedEof.into() } else { bad("connection closed") });
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| bad("header not utf-8"))?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let target = first.next().ok_or_else(|| bad("no target"))?;
    let version = first.next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let content_length: u64 = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.parse().map_err(|_| bad("bad content-length")))
        .transpose()?
        .unwrap_or(0);
    // Chunked bodies aren't understood: refusing them keeps the connection from going out of sync
    if headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding")) {
        return Err(bad("transfer-encoding not supported"));
    }
    let close = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("connection") && v.eq_ignore_ascii_case("close"));
    let keep_alive = version == "HTTP/1.1" && !close;
    let (path, query) = (percent_decode(path), parse_query(query));
    buf.drain(..head_end + 4);
    Ok(Request { method, path, query, headers, body: Vec::new(), content_length, keep_alive })
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

/// Write a response. `keep_alive`: leave the connection open for the next request
pub fn respond(stream: &mut impl Write, status: u16, content_type: &str, body: &[u8], keep_alive: bool) -> io::Result<()> {
    let head = head(status, content_type, body.len() as u64, &[], keep_alive);
    // One write: header and body in one TLS record where they fit
    let mut out = Vec::with_capacity(head.len() + body.len());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(body);
    stream.write_all(&out)?;
    stream.flush()
}

/// Write only the head of a response whose `len`-byte body the caller streams after it; `extra`: more headers
pub fn respond_head(stream: &mut impl Write, status: u16, content_type: &str, len: u64, extra: &[(&str, String)], keep_alive: bool) -> io::Result<()> {
    stream.write_all(head(status, content_type, len, extra, keep_alive).as_bytes())
}

fn head(status: u16, content_type: &str, len: u64, extra: &[(&str, String)], keep_alive: bool) -> String {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Service Unavailable",
    };
    let connection = if keep_alive { "keep-alive" } else { "close" };
    let mut more = String::new();
    for (k, v) in extra {
        more.push_str(&format!("{k}: {v}\r\n"));
    }
    // no-referrer: the scanned URL carries the token after #, which must not leak via Referer (browsers shouldn't send # anyway; this is an extra safeguard)
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\n{more}\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\nConnection: {connection}\r\n\r\n"
    )
}

/// `Content-Disposition` for a download: a plain-ASCII fallback name plus the exact UTF-8 name (RFC 6266 / 5987), so
/// Chinese names survive and nothing in the name can break the header
pub fn content_disposition(name: &str) -> String {
    let ascii: String = name.chars().map(|c| if c == ' ' || (c.is_ascii_graphic() && !"\"\\%;".contains(c)) { c } else { '_' }).collect();
    let mut exact = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            exact.push(b as char);
        } else {
            exact.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{exact}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// No usable Range header: the whole file
    Full,
    /// (start, length)
    Part(u64, u64),
    Unsatisfiable,
}

/// One `bytes=` range (`a-b`, `a-`, `-n`). Several ranges or anything not understood count as no range (the whole file)
pub fn parse_range(header: Option<&str>, size: u64) -> Range {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else { return Range::Full };
    if spec.contains(',') {
        return Range::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else { return Range::Full };
    let (a, b) = (a.trim(), b.trim());
    let num = |s: &str| s.parse::<u64>().ok();
    match (a.is_empty(), b.is_empty()) {
        (true, false) => match num(b) {
            Some(0) => Range::Unsatisfiable,
            Some(n) if size > 0 => Range::Part(size.saturating_sub(n), n.min(size)),
            Some(_) => Range::Unsatisfiable,
            None => Range::Full,
        },
        (false, _) => {
            let Some(start) = num(a) else { return Range::Full };
            let end = if b.is_empty() { Some(size.saturating_sub(1)) } else { num(b) };
            match end {
                None => Range::Full,
                Some(_) if start >= size => Range::Unsatisfiable,
                Some(end) if end < start => Range::Full,
                Some(end) => Range::Part(start, end.min(size - 1) - start + 1),
            }
        }
        (true, true) => Range::Full,
    }
}

/// 301 redirect (plain HTTP -> https)
pub fn redirect(stream: &mut impl Write, location: &str) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 301 Moved Permanently\r\nLocation: {location}\r\nContent-Length: 0\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_request_with_body() {
        let raw = b"POST /api/command?t=abc&pane=3 HTTP/1.1\r\nContent-Length: 5\r\nX-VG-Token: tok\r\n\r\nhello";
        let req = read_request(&mut &raw[..], &mut Vec::new()).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/api/command");
        assert_eq!(req.query("t"), Some("abc"));
        assert_eq!(req.query("pane"), Some("3"));
        assert_eq!(req.header("x-vg-token"), Some("tok"));
        assert_eq!(req.body, b"hello");
        assert!(req.keep_alive);
    }

    #[test]
    fn keeps_bytes_of_the_next_request() {
        let raw = b"POST /a HTTP/1.1\r\nContent-Length: 2\r\n\r\nhiGET /b HTTP/1.1\r\nConnection: close\r\n\r\n";
        let (mut stream, mut buf) = (&raw[..], Vec::new());
        let a = read_request(&mut stream, &mut buf).unwrap();
        assert_eq!((a.path.as_str(), a.body.as_slice()), ("/a", &b"hi"[..]));
        let b = read_request(&mut stream, &mut buf).unwrap();
        assert_eq!(b.path, "/b");
        assert!(!b.keep_alive && buf.is_empty());
        // Nothing more: a clean end, not an error in the middle of a request
        assert_eq!(read_request(&mut stream, &mut buf).err().map(|e| e.kind()), Some(io::ErrorKind::UnexpectedEof));
        let old = read_request(&mut &b"GET / HTTP/1.0\r\n\r\n"[..], &mut Vec::new()).unwrap();
        assert!(!old.keep_alive);
    }

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(percent_decode("a%20b+c"), "a b c");
        assert_eq!(percent_decode("%E4%BD%A0"), "你");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn rejects_oversized_body() {
        let raw = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1);
        assert!(read_request(&mut raw.as_bytes(), &mut Vec::new()).is_err());
        // The head alone is fine: the caller may stream the body instead
        let head = read_head(&mut raw.as_bytes(), &mut Vec::new()).unwrap();
        assert_eq!(head.content_length, MAX_BODY + 1);
        let chunked = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert!(read_head(&mut chunked.as_bytes(), &mut Vec::new()).is_err());
    }

    #[test]
    fn streams_a_body_and_keeps_the_next_request() {
        let raw = b"POST /up HTTP/1.1\r\nContent-Length: 10\r\n\r\n0123456789GET /next HTTP/1.1\r\n\r\n";
        // Tiny reads, so the body comes partly from the carried-over buffer and partly from the stream
        struct Trickle<'a>(&'a [u8]);
        impl Read for Trickle<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = out.len().min(self.0.len()).min(7);
                out[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let (mut stream, mut buf) = (Trickle(raw), Vec::new());
        let req = read_head(&mut stream, &mut buf).unwrap();
        let mut body = Body::new(&mut stream, &mut buf, req.content_length);
        let mut out = [0u8; 64];
        assert_eq!(body.read_full(&mut out).unwrap(), 10);
        assert_eq!(&out[..10], b"0123456789");
        assert_eq!(body.read_full(&mut out).unwrap(), 0);
        assert_eq!(read_request(&mut stream, &mut buf).unwrap().path, "/next");
        // Cut short: an error, not a short body
        let mut short = &b"abc"[..];
        let mut empty = Vec::new();
        assert!(Body::new(&mut short, &mut empty, 10).read_full(&mut out).is_err());
    }

    #[test]
    fn download_headers() {
        let cd = content_disposition("报告 2024.pdf");
        assert_eq!(cd, "attachment; filename=\"__ 2024.pdf\"; filename*=UTF-8''%E6%8A%A5%E5%91%8A%202024.pdf");
        let evil = content_disposition("a\"\r\nSet-Cookie: x;.txt");
        assert!(!evil.contains('\r') && !evil.contains('\n') && evil.matches('"').count() == 2, "{evil}");
        assert_eq!(parse_range(None, 100), Range::Full);
        assert_eq!(parse_range(Some("bytes=10-"), 100), Range::Part(10, 90));
        assert_eq!(parse_range(Some("bytes=10-19"), 100), Range::Part(10, 10));
        assert_eq!(parse_range(Some("bytes=90-500"), 100), Range::Part(90, 10));
        assert_eq!(parse_range(Some("bytes=-30"), 100), Range::Part(70, 30));
        assert_eq!(parse_range(Some("bytes=100-"), 100), Range::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), Range::Full);
        assert_eq!(parse_range(Some("items=1-2"), 100), Range::Full);
        let mut out = Vec::new();
        respond_head(&mut out, 206, "application/pdf", 10, &[("Content-Range", "bytes 0-9/100".into())], true).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("HTTP/1.1 206 Partial Content\r\n") && out.contains("\r\nContent-Range: bytes 0-9/100\r\n") && out.ends_with("\r\n\r\n"), "{out}");
    }
}
