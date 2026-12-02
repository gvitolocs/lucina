//! HTTP/1.1 as Fortuna speaks it to the gateway: one request at a time on a kept-alive TLS connection.
//!
//! - `head` writes a request's head (Host, the bearer when signed in, Content-Length).
//! - `Reader` takes the answer as it arrives, in pieces of any size: the status line, the headers it needs
//!   (Content-Length, Transfer-Encoding: chunked, Retry-After, Connection: close) and the body, with a hard cap
//!   (`rules::MAX_BODY`). Anything malformed is an error, never a guess.
//! - `Reader::streaming` takes a body of any length without keeping it: `feed_stream` hands each piece of it to a sink
//!   as it arrives (a Drive download writes it to the card). Its Content-Length and Content-Range are kept for the
//!   caller to check (`fortuna_drive::piece`).
//!
//! The bearer token goes into the head only; no other function sees it, and the head is never logged.

#![allow(clippy::type_complexity)] // the body sinks are `dyn FnMut` options
use alloc::string::String;
use alloc::vec::Vec;

use crate::rules;

/// What Fortuna tells the server it is (as the web app does, `X-Secretary-Client: web`, like Juno).
pub const CLIENT_CHANNEL: &str = "web";
const MAX_HEAD: usize = 8 * 1024;

/// A request's head. `token` is the device token (already checked by `rules::token_shape`).
#[allow(clippy::too_many_arguments)]
pub fn head(
    out: &mut Vec<u8>,
    method: &str,
    path: &str,
    host: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    length: Option<u32>,
    version: &str,
) {
    head_with(
        out,
        method,
        path,
        host,
        token,
        content_type,
        length,
        version,
        &[],
    );
}

/// `head` with more header lines (`Range` for a download piece). Names and values must hold no CR or LF.
#[allow(clippy::too_many_arguments)]
pub fn head_with(
    out: &mut Vec<u8>,
    method: &str,
    path: &str,
    host: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    length: Option<u32>,
    version: &str,
    extra: &[(&str, &str)],
) {
    let mut put = |s: &str| out.extend_from_slice(s.as_bytes());
    put(method);
    put(" ");
    put(path);
    put(" HTTP/1.1\r\nHost: ");
    put(host);
    put("\r\nUser-Agent: Fortuna/");
    put(version);
    put(" (Nintendo DSi)\r\nAccept: application/json\r\nX-Secretary-Client: ");
    put(CLIENT_CHANNEL);
    put("\r\nConnection: keep-alive\r\n");
    if let Some(t) = token {
        put("Authorization: Bearer ");
        put(t);
        put("\r\n");
    }
    if let Some(ct) = content_type {
        put("Content-Type: ");
        put(ct);
        put("\r\n");
    }
    if let Some(n) = length {
        put("Content-Length: ");
        let mut digits = [0u8; 10];
        put(dec(n, &mut digits));
        put("\r\n");
    }
    for (k, v) in extra {
        if k.bytes().chain(v.bytes()).any(|b| b == b'\r' || b == b'\n') {
            continue;
        }
        put(k);
        put(": ");
        put(v);
        put("\r\n");
    }
    put("\r\n");
}

/// `n` in decimal, in `buf`.
pub fn dec(mut n: u32, buf: &mut [u8; 10]) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    core::str::from_utf8(&buf[i..]).unwrap_or("0")
}

/// Percent-encodes a query value or a path segment (everything but unreserved characters).
pub fn escape(s: &str, out: &mut String) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            const H: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(H[(b >> 4) as usize] as char);
            out.push(H[(b & 15) as usize] as char);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpError {
    /// Not HTTP/1.x, a header line without a colon, a bad number.
    Malformed,
    /// The head passed 8 KB or the body `rules::MAX_BODY`.
    TooLarge,
    /// The connection ended before the answer did.
    Truncated,
    /// A streamed body's sink refused a piece (the card is full, the piece ran past what was asked for).
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    Length(u32),
    /// Chunk framing: the state of the size line or of the data.
    Chunked(Chunk),
    /// No length: the body runs to the end of the connection.
    ToClose,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chunk {
    Size {
        acc: u32,
        digits: u32,
    },
    /// After the size: an extension until the end of the line.
    Ext {
        size: u32,
    },
    SizeLf {
        size: u32,
    },
    Data {
        left: u32,
    },
    DataCr,
    DataLf,
    /// After the last chunk: trailer lines until an empty one.
    Trailer {
        empty: bool,
    },
    TrailerLf {
        empty: bool,
    },
}

/// One answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Response {
    pub status: u16,
    pub retry_after: Option<u32>,
    /// The server will close the connection after this answer.
    pub close: bool,
    pub body: Vec<u8>,
    /// The Content-Length, when the answer had one.
    pub length: Option<u32>,
    /// The Content-Range header's value (at most `MAX_RANGE` bytes), when the answer had one.
    pub content_range: Option<Vec<u8>>,
}

/// The longest Content-Range value kept: `bytes ` and three 19-digit numbers fit.
const MAX_RANGE: usize = 72;

/// Reads one answer from pieces of input.
pub struct Reader {
    head: Vec<u8>,
    head_done: bool,
    body: Body,
    resp: Response,
    done: bool,
    /// The answer to a HEAD request or a 204/304 has no body whatever the headers say.
    no_body: bool,
    /// The body goes to `feed_stream`'s sink, not into `Response::body`, and has no cap.
    stream: bool,
}

impl Default for Reader {
    fn default() -> Self {
        Reader::new(false)
    }
}

fn parse_u32(v: &[u8]) -> Option<u32> {
    if v.is_empty() || v.len() > 10 {
        return None;
    }
    let mut n: u64 = 0;
    for &b in v {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n * 10 + (b - b'0') as u64;
    }
    u32::try_from(n).ok()
}

fn trim(mut v: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = v {
        v = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = v {
        v = rest;
    }
    v
}

impl Reader {
    pub fn new(no_body: bool) -> Reader {
        Reader {
            head: Vec::new(),
            head_done: false,
            body: Body::None,
            resp: Response::default(),
            done: false,
            no_body,
            stream: false,
        }
    }

    /// A reader whose body is handed to `feed_stream`'s sink as it arrives, of any length.
    pub fn streaming() -> Reader {
        Reader {
            stream: true,
            ..Reader::new(false)
        }
    }

    pub fn done(&self) -> bool {
        self.done
    }

    /// The head has been read: `response` holds the status and the headers.
    pub fn head_done(&self) -> bool {
        self.head_done
    }

    /// The answer so far (its status and headers once `head_done`).
    pub fn response(&self) -> &Response {
        &self.resp
    }

    /// Takes the answer once `done`.
    pub fn finish(self) -> Response {
        self.resp
    }

    /// The connection ended: an answer that runs to the close is complete, any other is truncated.
    pub fn end(&mut self) -> Result<(), HttpError> {
        if self.done {
            return Ok(());
        }
        if self.head_done && self.body == Body::ToClose {
            self.done = true;
            self.resp.close = true;
            return Ok(());
        }
        Err(HttpError::Truncated)
    }

    /// Feeds input; returns how much of it belongs to this answer (the rest belongs to the next one).
    pub fn feed(&mut self, input: &[u8]) -> Result<usize, HttpError> {
        self.feed_inner(input, None)
    }

    /// `feed` for a `streaming` reader: each piece of the body goes to `sink` (false refuses it: `Refused`). It returns
    /// as soon as the head is read, so the caller can judge the head before the body flows; feed the rest again.
    pub fn feed_stream(
        &mut self,
        input: &[u8],
        sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<usize, HttpError> {
        self.feed_inner(input, Some(sink))
    }

    fn feed_inner<'s>(
        &mut self,
        mut input: &[u8],
        mut sink: Option<&mut (dyn FnMut(&[u8]) -> bool + 's)>,
    ) -> Result<usize, HttpError> {
        let total = input.len();
        while !input.is_empty() && !self.done {
            if !self.head_done {
                let used = self.feed_head(input)?;
                input = &input[used..];
                if self.stream && self.head_done {
                    // the caller looks at the head before any of the body reaches its sink
                    break;
                }
                continue;
            }
            let used = self.feed_body(input, sink.as_deref_mut())?;
            input = &input[used..];
        }
        Ok(total - input.len())
    }

    fn feed_head(&mut self, input: &[u8]) -> Result<usize, HttpError> {
        // Byte by byte up to the empty line, so that the body that follows is never taken as head.
        for (i, &b) in input.iter().enumerate() {
            self.head.push(b);
            if self.head.len() > MAX_HEAD {
                return Err(HttpError::TooLarge);
            }
            if self.head.ends_with(b"\r\n\r\n") {
                let interim = self.parse_head()?;
                self.head = Vec::new();
                if interim {
                    return Ok(i + 1);
                }
                self.head_done = true;
                if self.body == Body::None || self.body == Body::Length(0) {
                    self.done = true;
                }
                return Ok(i + 1);
            }
        }
        Ok(input.len())
    }

    fn parse_head(&mut self) -> Result<bool, HttpError> {
        let head = core::mem::take(&mut self.head);
        let mut lines = head[..head.len() - 4]
            .split(|&b| b == b'\n')
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
        let status = lines.next().ok_or(HttpError::Malformed)?;
        if !(status.starts_with(b"HTTP/1.1 ") || status.starts_with(b"HTTP/1.0 "))
            || status.len() < 12
        {
            return Err(HttpError::Malformed);
        }
        let code = parse_u32(&status[9..12]).ok_or(HttpError::Malformed)?;
        if !(100..=599).contains(&code) || status.get(12).is_some_and(|&b| b != b' ') {
            return Err(HttpError::Malformed);
        }
        self.resp.status = code as u16;
        let mut length: Option<u32> = None;
        let mut chunked = false;
        for line in lines {
            let colon = line
                .iter()
                .position(|&b| b == b':')
                .ok_or(HttpError::Malformed)?;
            let name = &line[..colon];
            let value = trim(&line[colon + 1..]);
            if name.eq_ignore_ascii_case(b"content-length") {
                let n = parse_u32(value).ok_or(HttpError::Malformed)?;
                if length.is_some_and(|l| l != n) {
                    return Err(HttpError::Malformed);
                }
                if n > rules::MAX_BODY && !self.stream {
                    return Err(HttpError::TooLarge);
                }
                length = Some(n);
                self.resp.length = Some(n);
            } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
                if value.eq_ignore_ascii_case(b"chunked") {
                    chunked = true;
                } else if !value.eq_ignore_ascii_case(b"identity") {
                    return Err(HttpError::Malformed);
                }
            } else if name.eq_ignore_ascii_case(b"content-range") {
                if value.len() > MAX_RANGE {
                    return Err(HttpError::Malformed);
                }
                self.resp.content_range = Some(value.to_vec());
            } else if name.eq_ignore_ascii_case(b"retry-after") {
                self.resp.retry_after = parse_u32(value);
            } else if name.eq_ignore_ascii_case(b"connection")
                && value.eq_ignore_ascii_case(b"close")
            {
                self.resp.close = true;
            }
        }
        // RFC 9112 6.3: a 1xx, 204 and 304 (and HEAD) have no body; chunked wins over a length, and both is suspicious.
        self.body = if self.no_body || code < 200 || code == 204 || code == 304 {
            Body::None
        } else if chunked {
            if length.is_some() {
                return Err(HttpError::Malformed);
            }
            Body::Chunked(Chunk::Size { acc: 0, digits: 0 })
        } else if let Some(n) = length {
            Body::Length(n)
        } else {
            self.resp.close = true;
            Body::ToClose
        };
        if code < 200 && code != 101 {
            // An interim answer (100 Continue): read the real one next.
            self.resp = Response::default();
            self.body = Body::None;
            return Ok(true);
        }
        Ok(false)
    }

    fn take(
        &mut self,
        remaining: u32,
        input: &[u8],
        sink: Option<&mut (dyn FnMut(&[u8]) -> bool + '_)>,
    ) -> Result<u32, HttpError> {
        let avail = input.len().min(u32::MAX as usize) as u32;
        if self.stream {
            // nothing is held: the cap is the sink's business
            let n = rules::body_take(remaining, avail, 0, u32::MAX).ok_or(HttpError::TooLarge)?;
            let sink = sink.ok_or(HttpError::Refused)?;
            if n > 0 && !sink(&input[..n as usize]) {
                return Err(HttpError::Refused);
            }
            return Ok(n);
        }
        let held = self.resp.body.len() as u32;
        let n =
            rules::body_take(remaining, avail, held, rules::MAX_BODY).ok_or(HttpError::TooLarge)?;
        self.resp.body.extend_from_slice(&input[..n as usize]);
        Ok(n)
    }

    fn feed_body(
        &mut self,
        input: &[u8],
        sink: Option<&mut (dyn FnMut(&[u8]) -> bool + '_)>,
    ) -> Result<usize, HttpError> {
        match self.body {
            Body::None => {
                self.done = true;
                Ok(0)
            }
            Body::Length(left) => {
                let n = self.take(left, input, sink)?;
                self.body = Body::Length(left - n);
                if left == n {
                    self.done = true;
                }
                Ok(n as usize)
            }
            Body::ToClose => {
                let n = self.take(u32::MAX, input, sink)?;
                Ok(n as usize)
            }
            Body::Chunked(c) => self.feed_chunk(c, input, sink),
        }
    }

    fn feed_chunk(
        &mut self,
        c: Chunk,
        input: &[u8],
        sink: Option<&mut (dyn FnMut(&[u8]) -> bool + '_)>,
    ) -> Result<usize, HttpError> {
        let b = input[0];
        let next = match c {
            Chunk::Size { acc, digits } => {
                let v = rules::hex_value(b);
                if v < 16 {
                    Chunk::Size {
                        acc: rules::push_hex(acc, v).ok_or(HttpError::TooLarge)?,
                        digits: digits + 1,
                    }
                } else if digits == 0 {
                    return Err(HttpError::Malformed);
                } else if b == b';' || b == b' ' || b == b'\t' {
                    Chunk::Ext { size: acc }
                } else if b == b'\r' {
                    Chunk::SizeLf { size: acc }
                } else {
                    return Err(HttpError::Malformed);
                }
            }
            Chunk::Ext { size } => {
                if b == b'\r' {
                    Chunk::SizeLf { size }
                } else if b == b'\n' {
                    return Err(HttpError::Malformed);
                } else {
                    Chunk::Ext { size }
                }
            }
            Chunk::SizeLf { size } => {
                if b != b'\n' {
                    return Err(HttpError::Malformed);
                }
                if size == 0 {
                    Chunk::Trailer { empty: true }
                } else {
                    Chunk::Data { left: size }
                }
            }
            Chunk::Data { left } => {
                let n = self.take(left, input, sink)?;
                self.body = Body::Chunked(if n == left {
                    Chunk::DataCr
                } else {
                    Chunk::Data { left: left - n }
                });
                return Ok(n as usize);
            }
            Chunk::DataCr => {
                if b != b'\r' {
                    return Err(HttpError::Malformed);
                }
                Chunk::DataLf
            }
            Chunk::DataLf => {
                if b != b'\n' {
                    return Err(HttpError::Malformed);
                }
                Chunk::Size { acc: 0, digits: 0 }
            }
            Chunk::Trailer { empty } => {
                if b == b'\r' {
                    Chunk::TrailerLf { empty }
                } else {
                    Chunk::Trailer { empty: false }
                }
            }
            Chunk::TrailerLf { empty } => {
                if b != b'\n' {
                    return Err(HttpError::Malformed);
                }
                if empty {
                    self.done = true;
                    return Ok(1);
                }
                Chunk::Trailer { empty: true }
            }
        };
        self.body = Body::Chunked(next);
        Ok(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn read_all(pieces: &[&[u8]]) -> Result<(Response, usize), HttpError> {
        let mut r = Reader::new(false);
        let mut used = 0;
        for p in pieces {
            used += r.feed(p)?;
            if r.done() {
                break;
            }
        }
        if !r.done() {
            r.end()?;
        }
        Ok((r.finish(), used))
    }

    #[test]
    fn a_length_answer_in_every_split() {
        let a = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}EXTRA";
        for cut in 0..a.len() {
            let (r, used) = read_all(&[&a[..cut], &a[cut..]]).unwrap();
            assert_eq!(r.status, 200);
            assert_eq!(r.body, b"{\"ok\":true}");
            assert_eq!(used, a.len() - 5, "cut {cut}");
        }
    }

    #[test]
    fn chunked_byte_by_byte_with_extensions_and_trailers() {
        let a = b"HTTP/1.1 201 Created\r\ntransfer-encoding: Chunked\r\nRetry-After: 7\r\n\r\n4;x=y\r\nWiki\r\n5\r\npedia\r\nE\r\n in\r\n\r\nchunks.\r\n0\r\nX-T: 1\r\n\r\nNEXT";
        let pieces: Vec<&[u8]> = a.chunks(1).collect();
        let (r, used) = read_all(&pieces).unwrap();
        assert_eq!(r.status, 201);
        assert_eq!(r.retry_after, Some(7));
        assert_eq!(r.body, b"Wikipedia in\r\n\r\nchunks.");
        assert_eq!(used, a.len() - 4);
    }

    #[test]
    fn bad_and_huge_answers_are_refused() {
        assert_eq!(
            read_all(&[b"HTTP/2 200\r\n\r\n"]).unwrap_err(),
            HttpError::Malformed
        );
        assert_eq!(
            read_all(&[b"HTTP/1.1 200 OK\r\nContent-Length: 9999999\r\n\r\n"]).unwrap_err(),
            HttpError::TooLarge
        );
        assert_eq!(
            read_all(&[b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n"])
                .unwrap_err(),
            HttpError::Malformed
        );
        assert_eq!(
            read_all(&[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nFFFFFFFFF\r\n"])
                .unwrap_err(),
            HttpError::TooLarge
        );
        assert_eq!(
            read_all(&[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"])
                .unwrap_err(),
            HttpError::Malformed
        );
        assert_eq!(
            read_all(&[
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 3\r\n\r\n"
            ])
            .unwrap_err(),
            HttpError::Malformed
        );
        assert_eq!(
            read_all(&[b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab"]).unwrap_err(),
            HttpError::Truncated
        );
        let big = vec![b'a'; 9000];
        assert_eq!(
            read_all(&[b"HTTP/1.1 200 OK\r\nX: ", &big]).unwrap_err(),
            HttpError::TooLarge
        );
    }

    #[test]
    fn no_length_runs_to_the_close_and_204_has_no_body() {
        let (r, _) = read_all(&[b"HTTP/1.0 200 OK\r\n\r\nhello"]).unwrap();
        assert_eq!(r.body, b"hello");
        assert!(r.close);
        let (r, used) =
            read_all(&[b"HTTP/1.1 204 No Content\r\nContent-Length: 4\r\n\r\nabcd"]).unwrap();
        assert!(r.body.is_empty());
        assert_eq!(used, 46);
        let (r, _) = read_all(&[
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        ])
        .unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"ok"[..]));
    }

    fn stream_all(pieces: &[&[u8]], cap: usize) -> Result<(Response, Vec<u8>), HttpError> {
        let mut r = Reader::streaming();
        let mut got = Vec::new();
        for p in pieces {
            let mut sink = |b: &[u8]| {
                if got.len() + b.len() > cap {
                    return false;
                }
                got.extend_from_slice(b);
                true
            };
            let mut at = 0;
            while at < p.len() && !r.done() {
                at += r.feed_stream(&p[at..], &mut sink)?;
            }
            if r.done() {
                break;
            }
        }
        if !r.done() {
            r.end()?;
        }
        Ok((r.finish(), got))
    }

    #[test]
    fn a_streamed_body_goes_to_the_sink_in_every_split_and_is_never_held() {
        let a = b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 10-19/100\r\nContent-Length: 10\r\n\r\n0123456789NEXT";
        for cut in 0..a.len() {
            let (r, got) = stream_all(&[&a[..cut], &a[cut..]], 1 << 20).unwrap();
            assert_eq!(
                (r.status, r.length, r.content_range.as_deref()),
                (206, Some(10), Some(&b"bytes 10-19/100"[..])),
                "cut {cut}"
            );
            assert_eq!(got, b"0123456789");
            assert!(r.body.is_empty());
        }
        // chunked, byte by byte
        let c = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
        let pieces: Vec<&[u8]> = c.chunks(1).collect();
        let (_, got) = stream_all(&pieces, 1 << 20).unwrap();
        assert_eq!(got, b"abcde");
    }

    #[test]
    fn a_streamed_body_has_no_cap_but_its_sink_may_refuse() {
        // 3 GB announced: a buffering reader refuses it, a streaming one takes what comes
        let h = b"HTTP/1.1 200 OK\r\nContent-Length: 3000000000\r\n\r\n";
        assert_eq!(read_all(&[h]).unwrap_err(), HttpError::TooLarge);
        let mut r = Reader::streaming();
        let mut n = 0usize;
        let mut sink = |b: &[u8]| {
            n += b.len();
            true
        };
        assert_eq!(r.feed_stream(h, &mut sink).unwrap(), h.len());
        assert!(r.head_done() && r.response().length == Some(3_000_000_000));
        let block = vec![7u8; 600 * 1024];
        assert_eq!(r.feed_stream(&block, &mut sink).unwrap(), block.len());
        assert!(!r.done());
        assert_eq!(r.end().unwrap_err(), HttpError::Truncated);
        assert_eq!(n, block.len());
        // the sink says no
        let a = b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n12345678";
        assert_eq!(stream_all(&[a], 4).unwrap_err(), HttpError::Refused);
        // an absurd Content-Range is refused, not kept
        let mut long = Vec::from(&b"HTTP/1.1 206 X\r\nContent-Range: bytes "[..]);
        long.extend_from_slice(&[b'1'; 80]);
        long.extend_from_slice(b"\r\n\r\n");
        assert_eq!(stream_all(&[&long], 10).unwrap_err(), HttpError::Malformed);
    }

    #[test]
    fn heads() {
        let mut v = Vec::new();
        head(
            &mut v,
            "POST",
            "/v1/chat",
            "getsecretary.tech",
            Some("sec_x"),
            Some("application/json"),
            Some(12),
            "1.54",
        );
        let s = core::str::from_utf8(&v).unwrap();
        assert!(s.starts_with("POST /v1/chat HTTP/1.1\r\nHost: getsecretary.tech\r\n"));
        assert!(s.contains("Authorization: Bearer sec_x\r\n"));
        assert!(s.contains("Content-Length: 12\r\n"));
        assert!(s.ends_with("\r\n\r\n"));
        let mut v = Vec::new();
        head_with(
            &mut v,
            "GET",
            "/x",
            "h",
            None,
            None,
            None,
            "1",
            &[("Range", "bytes=0-9"), ("X-Bad", "a\r\nInjected: 1")],
        );
        let s = core::str::from_utf8(&v).unwrap();
        assert!(s.contains("\r\nRange: bytes=0-9\r\n\r\n"));
        assert!(!s.contains("Injected"));
        let mut e = String::new();
        escape("a b/ü?", &mut e);
        assert_eq!(e, "a%20b%2F%C3%BC%3F");
        let mut d = [0u8; 10];
        assert_eq!(dec(0, &mut d), "0");
        assert_eq!(dec(u32::MAX, &mut d), "4294967295");
    }
}
