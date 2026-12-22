use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, StatusCode};
use http_body::{Body, Frame, SizeHint};
use serde_json::json;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;

pub const DEFAULT_FILE_CHUNK_SIZE: usize = 64 * 1024;

/// Response body representation supporting empty, buffered, streamed file, and channel streams.
#[derive(Debug)]
pub enum CoreBody {
    Empty,
    Full(Bytes),
    File {
        file: tokio::fs::File,
        len: u64,
        chunk_size: usize,
    },
    Channel(mpsc::Receiver<Result<Bytes, io::Error>>),
}

impl CoreBody {
    /// Exact byte length when known statically (returns `None` for open-ended streams).
    pub fn len_hint(&self) -> Option<u64> {
        match self {
            CoreBody::Empty => Some(0),
            CoreBody::Full(b) => Some(b.len() as u64),
            CoreBody::File { len, .. } => Some(*len),
            CoreBody::Channel(_) => None,
        }
    }

    pub fn len(&self) -> usize {
        self.len_hint().unwrap_or(0) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len_hint() == Some(0)
    }

    pub fn into_hyper_body(self) -> HyperBody {
        match self {
            CoreBody::Empty => HyperBody(HyperBodyInner::Empty),
            CoreBody::Full(bytes) => {
                let len = bytes.len() as u64;
                HyperBody(HyperBodyInner::Full {
                    bytes: Some(bytes),
                    len,
                })
            }
            CoreBody::File {
                file,
                len,
                chunk_size,
            } => HyperBody(HyperBodyInner::File(FileStream {
                file,
                remaining: len,
                chunk_size: chunk_size.max(4096),
                buf: vec![0u8; chunk_size.max(4096)],
            })),
            CoreBody::Channel(rx) => HyperBody(HyperBodyInner::Channel(rx)),
        }
    }
}

struct FileStream {
    file: tokio::fs::File,
    remaining: u64,
    chunk_size: usize,
    buf: Vec<u8>,
}

enum HyperBodyInner {
    Empty,
    Full { bytes: Option<Bytes>, len: u64 },
    File(FileStream),
    Channel(mpsc::Receiver<Result<Bytes, io::Error>>),
}

/// Zero-copy Hyper `Body` wrapper backing all Sadeh response modes.
pub struct HyperBody(HyperBodyInner);

impl Body for HyperBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        // SAFETY: we only access inner fields without moving pinned `tokio::fs::File`
        // (we use `Pin::new(&mut fs.file)` below).
        let inner = &mut self.get_mut().0;
        match inner {
            HyperBodyInner::Empty => Poll::Ready(None),
            HyperBodyInner::Full { bytes, .. } => match bytes.take() {
                Some(b) if !b.is_empty() => Poll::Ready(Some(Ok(Frame::data(b)))),
                _ => Poll::Ready(None),
            },
            HyperBodyInner::File(fs) => {
                if fs.remaining == 0 {
                    return Poll::Ready(None);
                }
                let to_read = (fs.remaining.min(fs.chunk_size as u64)) as usize;
                let mut read_buf = ReadBuf::new(&mut fs.buf[..to_read]);
                match Pin::new(&mut fs.file).poll_read(cx, &mut read_buf) {
                    Poll::Ready(Ok(())) => {
                        let filled = read_buf.filled();
                        if filled.is_empty() {
                            fs.remaining = 0;
                            Poll::Ready(None)
                        } else {
                            fs.remaining = fs.remaining.saturating_sub(filled.len() as u64);
                            Poll::Ready(Some(Ok(Frame::data(Bytes::copy_from_slice(filled)))))
                        }
                    }
                    Poll::Ready(Err(err)) => {
                        fs.remaining = 0;
                        Poll::Ready(Some(Err(err)))
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
            HyperBodyInner::Channel(rx) => match rx.poll_recv(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if chunk.is_empty() {
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    } else {
                        Poll::Ready(Some(Ok(Frame::data(chunk))))
                    }
                }
                Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.0 {
            HyperBodyInner::Empty => true,
            HyperBodyInner::Full { bytes, .. } => bytes.is_none(),
            HyperBodyInner::File(fs) => fs.remaining == 0,
            HyperBodyInner::Channel(_) => false,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.0 {
            HyperBodyInner::Empty => SizeHint::with_exact(0),
            HyperBodyInner::Full { len, .. } => SizeHint::with_exact(*len),
            HyperBodyInner::File(fs) => SizeHint::with_exact(fs.remaining),
            HyperBodyInner::Channel(_) => SizeHint::default(),
        }
    }
}

/// Runtime-agnostic HTTP response returned by a [`crate::HandlerAdapter`].
#[derive(Debug)]
pub struct CoreResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: CoreBody,
}

impl CoreResponse {
    pub fn new(status: StatusCode, headers: HeaderMap, body: CoreBody) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn empty(status: StatusCode) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: CoreBody::Empty,
        }
    }

    pub fn text(status: StatusCode, body: impl Into<Bytes>) -> Self {
        let mut headers = HeaderMap::with_capacity(4);
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        Self {
            status,
            headers,
            body: CoreBody::Full(body.into()),
        }
    }

    pub fn json_bytes(status: StatusCode, body: impl Into<Bytes>) -> Self {
        let mut headers = HeaderMap::with_capacity(4);
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        Self {
            status,
            headers,
            body: CoreBody::Full(body.into()),
        }
    }

    pub fn error_json(status: StatusCode, message: &str) -> Self {
        let payload = serde_json::to_vec(&json!({ "error": message }))
            .unwrap_or_else(|_| b"{\"error\":\"Internal Server Error\"}".to_vec());
        Self::json_bytes(status, payload)
    }

    /// Strip the body for `HEAD` responses while preserving an accurate `Content-Length`.
    pub fn strip_body_preserve_length(&mut self) {
        if !self.headers.contains_key(CONTENT_LENGTH) {
            if let Some(len) = self.body.len_hint() {
                if let Ok(len_val) = HeaderValue::from_str(&len.to_string()) {
                    self.headers.insert(CONTENT_LENGTH, len_val);
                }
            }
        }
        self.body = CoreBody::Empty;
    }
}
