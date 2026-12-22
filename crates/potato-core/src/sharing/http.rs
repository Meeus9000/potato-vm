//! The part of HTTP that sharing needs. Software in macOS can send anything
//! here, so all sizes have a limit.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

const LONGEST_HEAD: usize = 16 * 1024;
const LONGEST_CHUNK_LINE: usize = 1024;
/// How long the other side may stay silent in the middle of a request.
const SILENCE: Duration = Duration::from_secs(60);
/// How often a waiting connection looks whether sharing is still on.
const POLL: Duration = Duration::from_millis(250);

/// A connection that ends as soon as `open` says so.
pub struct Connection<F> {
    stream: TcpStream,
    open: F,
}

impl<F: Fn() -> bool> Connection<F> {
    pub fn new(stream: TcpStream, open: F) -> io::Result<BufReader<Self>> {
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(POLL))?;
        stream.set_write_timeout(Some(SILENCE))?;
        Ok(BufReader::with_capacity(64 * 1024, Self { stream, open }))
    }

    fn check(&self) -> io::Result<()> {
        if (self.open)() {
            Ok(())
        } else {
            Err(io::ErrorKind::ConnectionAborted.into())
        }
    }
}

impl<F: Fn() -> bool> Read for Connection<F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = Instant::now();
        loop {
            self.check()?;
            match self.stream.read(buffer) {
                Err(error) if is_timeout(&error) && start.elapsed() < SILENCE => {}
                result => {
                    self.check()?;
                    return result;
                }
            }
        }
    }
}

impl<F: Fn() -> bool> Write for Connection<F> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.check()?;
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
}

impl Request {
    /// Reads up to the empty line. `None` means that no other request comes.
    pub fn read(from: &mut impl BufRead) -> io::Result<Option<Self>> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let before = head.len();
            let mut rest = from.by_ref().take((LONGEST_HEAD - before) as u64);
            if rest.read_until(b'\n', &mut head)? == 0 {
                return if head.is_empty() {
                    Ok(None)
                } else {
                    Err(invalid())
                };
            }
        }
        Self::parse(&head).map(Some).ok_or_else(invalid)
    }

    fn parse(head: &[u8]) -> Option<Self> {
        let mut lines = std::str::from_utf8(head).ok()?.trim_end().split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, path) = (first.next()?, first.next()?);
        if first.next() != Some("HTTP/1.1") || first.next().is_some() || !path.starts_with('/') {
            return None;
        }
        let headers = lines
            .map(|line| {
                let (name, value) = line.split_once(':')?;
                let valid = !name.is_empty() && !name.contains([' ', '\t']);
                valid.then(|| (name.to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            method: method.into(),
            path: path.into(),
            headers,
        })
    }

    /// The value of a header, if it is there exactly once.
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut values = self.headers.iter().filter(|(other, _)| other == name);
        let (_, value) = values.next()?;
        values.next().is_none().then_some(value)
    }

    fn has(&self, name: &str) -> bool {
        self.headers.iter().any(|(other, _)| other == name)
    }

    /// The content that follows the request.
    pub fn body<'a, R: BufRead>(&self, from: &'a mut R) -> io::Result<Body<'a, R>> {
        let (left, chunked) = match (self.has("content-length"), self.has("transfer-encoding")) {
            (false, false) => (0, false),
            (true, false) => {
                let length = self.header("content-length").ok_or_else(invalid)?;
                if !length.bytes().all(|digit| digit.is_ascii_digit()) {
                    return Err(invalid());
                }
                (length.parse().map_err(|_| invalid())?, false)
            }
            (false, true) => match self.header("transfer-encoding") {
                Some(kind) if kind.eq_ignore_ascii_case("chunked") => (0, true),
                _ => return Err(invalid()),
            },
            // Two lengths for one request are a known trick.
            (true, true) => return Err(invalid()),
        };
        Ok(Body {
            from,
            left,
            chunked,
            started: false,
        })
    }

    pub fn wants_continue(&self) -> bool {
        self.header("expect")
            .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"))
    }
}

pub struct Body<'a, R> {
    from: &'a mut R,
    /// Bytes until the end of the content, or of this chunk.
    left: u64,
    chunked: bool,
    started: bool,
}

impl<R: BufRead> Body<'_, R> {
    fn line(&mut self) -> io::Result<String> {
        let mut line = Vec::new();
        self.from
            .by_ref()
            .take(LONGEST_CHUNK_LINE as u64)
            .read_until(b'\n', &mut line)?;
        let line = line.strip_suffix(b"\r\n").ok_or_else(invalid)?;
        String::from_utf8(line.to_vec()).map_err(|_| invalid())
    }

    fn next_chunk(&mut self) -> io::Result<()> {
        if self.started && !self.line()?.is_empty() {
            return Err(invalid());
        }
        self.started = true;
        let line = self.line()?;
        let size = line.split(';').next().unwrap_or_default().trim();
        if size.is_empty() || !size.bytes().all(|digit| digit.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        self.left = u64::from_str_radix(size, 16).map_err(|_| invalid())?;
        if self.left == 0 {
            self.chunked = false;
            // Headers can follow the last chunk; nobody needs them.
            for _ in 0..16 {
                if self.line()?.is_empty() {
                    return Ok(());
                }
            }
            return Err(invalid());
        }
        Ok(())
    }

    /// Skips what is left, so the next request can follow. Fails when that
    /// would take long.
    pub fn finish(mut self) -> io::Result<()> {
        const MOST: u64 = 1024 * 1024;
        let skipped = io::copy(&mut self.by_ref().take(MOST), &mut io::sink())?;
        if skipped == MOST {
            return Err(invalid());
        }
        Ok(())
    }
}

impl<R: BufRead> Read for Body<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.left == 0 && self.chunked {
            self.next_chunk()?;
        }
        if self.left == 0 {
            return Ok(0);
        }
        let most = buffer.len().min(self.left.try_into().unwrap_or(usize::MAX));
        let count = self.from.read(&mut buffer[..most])?;
        if count == 0 {
            // The file must not look complete when it is not.
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= count as u64;
        Ok(count)
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub content: Content,
}

pub enum Content {
    Bytes(Vec<u8>),
    /// The next bytes of a file.
    File(std::fs::File, u64),
}

impl Response {
    pub fn new(status: u16) -> Self {
        Self::with(status, Vec::new())
    }

    pub fn with(status: u16, content: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            content: Content::Bytes(content.into()),
        }
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    /// `head_only` leaves out the content, but not its length.
    pub fn send(self, to: &mut impl Write, head_only: bool) -> io::Result<()> {
        let length = match &self.content {
            Content::Bytes(bytes) => bytes.len() as u64,
            Content::File(_, length) => *length,
        };
        let mut head = format!("HTTP/1.1 {} {}\r\n", self.status, reason(self.status));
        for (name, value) in &self.headers {
            head += &format!("{name}: {value}\r\n");
        }
        if !matches!(self.status, 204 | 304) {
            head += &format!("Content-Length: {length}\r\n");
        }
        head += "\r\n";
        to.write_all(head.as_bytes())?;
        if !head_only {
            match self.content {
                Content::Bytes(bytes) => to.write_all(&bytes)?,
                Content::File(file, length) => {
                    if io::copy(&mut file.take(length), to)? != length {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
            }
        }
        to.flush()
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        304 => "Not Modified",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        416 => "Range Not Satisfiable",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}

/// Whether the other side was only silent.
pub fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> io::Result<(Request, String)> {
        let mut from = text.as_bytes();
        let request = Request::read(&mut from)?.ok_or_else(invalid)?;
        let mut content = String::new();
        request.body(&mut from)?.read_to_string(&mut content)?;
        Ok((request, content))
    }

    #[test]
    fn reads_requests() {
        let (request, content) =
            read("PUT /a HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nhello, rest").unwrap();
        assert_eq!((&*request.method, &*request.path), ("PUT", "/a"));
        assert_eq!(request.header("host"), Some("x"));
        assert_eq!(content, "hello");
        let (_, content) = read(
            "PUT /a HTTP/1.1\r\nTransfer-Encoding: Chunked\r\n\r\n3\r\nhel\r\n2;x=y\r\nlo\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!(content, "hello");
        assert!(Request::read(&mut &b""[..]).unwrap().is_none());
    }

    #[test]
    fn refuses_broken_requests() {
        for text in [
            "GET /a\r\n\r\n",
            "GET a HTTP/1.1\r\n\r\n",
            "GET /a HTTP/1.1\r\nbad line\r\n\r\n",
            "GET /a HTTP/1.1\r\nHost : x\r\n\r\n",
            "GET /a HTTP/1.1\r\nHost: x",
            "PUT /a HTTP/1.1\r\nContent-Length: 5\r\n\r\nhell",
            "PUT /a HTTP/1.1\r\nContent-Length: -5\r\n\r\nhello",
            "PUT /a HTTP/1.1\r\nContent-Length: +5\r\n\r\nhello",
            "PUT /a HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello",
            "PUT /a HTTP/1.1\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\nhello",
            "PUT /a HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\nhello",
            "PUT /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello",
            "PUT /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n-5\r\nhello\r\n0\r\n\r\n",
            "PUT /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffff\r\n",
        ] {
            assert!(read(text).is_err(), "{text}");
        }
        let endless = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(LONGEST_HEAD));
        assert!(read(&endless).is_err());
    }
}
