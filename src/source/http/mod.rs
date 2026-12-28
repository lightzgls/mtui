//! Shared HTTP transport for YouTube Music metadata endpoints.

pub(crate) mod body;
pub(in crate::source) mod json;
#[cfg(test)]
pub(crate) mod test_http;

use std::time::Duration;
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

use anyhow::{Context, Result};
use futures_util::stream::{self, StreamExt};

use crate::runtime::config::Cookies;

#[derive(Clone)]
pub struct Cancellation { generation: Arc<AtomicU64>, expected: u64 }
impl Cancellation {
    pub fn capture(generation: Arc<AtomicU64>) -> Self {
        let expected = generation.load(Ordering::SeqCst);
        Self { generation, expected }
    }
    pub fn active(&self) -> bool { self.expected == self.generation.load(Ordering::SeqCst) }
    pub async fn run<T>(&self, task: impl std::future::Future<Output=Result<T>>) -> Result<T> {
        let mut task = std::pin::pin!(task);
        loop {
            if !self.active() { anyhow::bail!("request was superseded"); }
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(40), &mut task).await { return result; }
        }
    }
}

/// For requests that a page of YouTube Music makes itself.
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// A reusable client and runtime for synchronous source workers.
pub struct Http {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
    cancel: Option<Cancellation>,
    signed_out: bool,
}

impl Http {
    pub fn new() -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("could not start a runtime for YouTube Music calls")?;
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .context("could not build the YouTube Music HTTP client")?;
        Ok(Self { client, runtime, cancel: None, signed_out: false })
    }

    /// A client that never sends the user's account, whoever asks it to.
    ///
    /// Downloads use it: YouTube may suspend accounts over bulk downloading,
    /// so nothing about a download may be traceable to one.
    pub fn signed_out() -> Result<Self> {
        Ok(Self { signed_out: true, ..Self::new()? })
    }

    /// The account a request may carry.
    pub(super) fn account<'a>(&self, cookies: Option<&'a Cookies>) -> Option<&'a Cookies> {
        cookies.filter(|_| !self.signed_out)
    }

    pub fn set_cancellation(&mut self, cancel: Option<Cancellation>) { self.cancel = cancel; }

    pub(super) fn send(&self, request: reqwest::RequestBuilder) -> Result<(u16, Vec<u8>)> {
        let task = async {
            let response = request.send().await?;
            let status = response.status().as_u16();
            let bytes = crate::source::http::body::read(response, MAX_BODY_BYTES).await?;
            Ok((status, bytes))
        };
        self.wait(task)
    }

    /// Reads a page while it arrives, so that neither the reply nor the parts of
    /// it that nobody needs are ever held whole. `unused` names more of those.
    ///
    /// The outer error is the connection's, the inner one the page's: whether
    /// an unreadable page matters depends on the status.
    pub(super) fn read_page(&self, request: reqwest::RequestBuilder, unused: &[&str]) -> Result<(u16, Result<serde_json::Value>)> {
        let response = self.wait(async { Ok(request.send().await?) })?;
        let status = response.status().as_u16();
        if response.content_length().is_some_and(|length| length > MAX_BODY_BYTES as u64) {
            anyhow::bail!("response exceeds the {} KiB limit", MAX_BODY_BYTES / 1024);
        }
        let mut body = Arriving { http: self, response, chunk: Default::default(), left: MAX_BODY_BYTES, failure: None };
        let page = json::read(std::io::BufReader::new(&mut body), unused);
        match body.failure {
            Some(failure) => Err(failure),
            None => Ok((status, page)),
        }
    }

    fn wait<T>(&self, task: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.runtime.block_on(async {
            if let Some(cancel) = &self.cancel { cancel.run(task).await } else { task.await }
        })
    }

    pub(super) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Optional category reads share a pool and run two at a time. Parse each
    /// bounded body immediately so raw responses do not accumulate in memory.
    pub(super) fn send_many<T>(&self, requests: Vec<reqwest::RequestBuilder>, parse: impl Fn(usize, u16, &[u8]) -> Result<T>) -> Result<Vec<Result<T>>> {
        let task = async {
            let results = stream::iter(requests.into_iter().enumerate()).map(|(index, request)| {
                let parse = &parse;
                async move {
                    let response = request.send().await?;
                    let status = response.status().as_u16();
                    let body = crate::source::http::body::read(response, MAX_BODY_BYTES).await?;
                    parse(index, status, &body)
                }
            }).buffered(2).collect().await;
            Ok(results)
        };
        self.wait(task)
    }
}

/// The body of a reply, read as it arrives.
struct Arriving<'a> {
    http: &'a Http,
    response: reqwest::Response,
    chunk: bytes::Bytes,
    left: usize,
    /// What ended the body early, kept because a reader can only say that it failed.
    failure: Option<anyhow::Error>,
}

impl std::io::Read for Arriving<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.chunk.is_empty() {
            let next = match self.http.wait(async { Ok(self.response.chunk().await?) }) {
                Ok(Some(chunk)) if chunk.len() > self.left => Err(anyhow::anyhow!("response exceeds the {} KiB limit", MAX_BODY_BYTES / 1024)),
                other => other,
            };
            match next {
                Ok(Some(chunk)) => { self.left -= chunk.len(); self.chunk = chunk; }
                Ok(None) => return Ok(0),
                Err(failure) => { self.failure = Some(failure); return Err(std::io::ErrorKind::Other.into()); }
            }
        }
        let count = out.len().min(self.chunk.len());
        out[..count].copy_from_slice(&self.chunk.split_to(count));
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::http::test_http::{serve, immediate};
    #[test]
    fn a_signed_out_client_never_sends_the_account() {
        use crate::source::catalog::home::post_request_as;
        use reqwest::header::{AUTHORIZATION, COOKIE};
        let cookies = Cookies::from_header("SAPISID=secret; SID=secret").unwrap();
        let headers = |http: &Http| {
            post_request_as(http, "https://music.youtube.com/", Some(&cookies), "1", serde_json::json!({}))
                .unwrap()
                .build()
                .unwrap()
                .headers()
                .clone()
        };
        let signed_in = headers(&Http::new().unwrap());
        assert!(signed_in.contains_key(COOKIE) && signed_in.contains_key(AUTHORIZATION));
        let signed_out = headers(&Http::signed_out().unwrap());
        assert!(!signed_out.contains_key(COOKIE) && !signed_out.contains_key(AUTHORIZATION));
        assert!(!format!("{signed_out:?}").contains("secret"));
    }

    #[test]
    fn obsolete_reads_cancel_during_the_response_body() {
        let (url, server) = serve(vec![(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nx".to_vec(), Duration::from_secs(2))]);
        let generation = Arc::new(AtomicU64::new(0));
        let mut http = Http::new().unwrap();
        http.set_cancellation(Some(Cancellation::capture(generation.clone())));
        let change = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            generation.fetch_add(1, Ordering::SeqCst);
        });
        let start = std::time::Instant::now();
        let error = http.send(http.client().get(url)).unwrap_err();
        assert!(error.to_string().contains("superseded"), "{error:#}");
        assert!(start.elapsed() < Duration::from_secs(1));
        change.join().unwrap(); server.join().unwrap();
    }
    #[test]
    fn pages_are_read_as_they_arrive_and_keep_the_reason_they_failed() {
        let reply = |head: &str, body: &str| format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n{body}").into_bytes();
        let chunked = "Transfer-Encoding: chunked";
        let generation = Arc::new(AtomicU64::new(0));
        let mut http = Http::new().unwrap();
        http.set_cancellation(Some(Cancellation::capture(generation.clone())));
        let (url, server) = serve(vec![
            immediate(&reply(&format!("200 OK\r\n{chunked}"), "7\r\n{\"a\":[1\r\n12\r\n,2],\"menu\":{\"x\":1}\r\n1\r\n}\r\n0\r\n\r\n")),
            immediate(&reply("503 Busy", "<html>")),
            immediate(&reply("200 OK\r\nContent-Length: 50", "{\"a\":")),
            immediate(&reply(&format!("200 OK\r\nContent-Length: {}", MAX_BODY_BYTES + 1), "")),
            (reply("200 OK\r\nContent-Length: 50", "{\"a\":"), Duration::from_secs(2)),
        ]);
        let get = || http.read_page(http.client().get(&url), &["menu"]);
        let (status, page) = get().unwrap();
        assert_eq!((status, page.unwrap()), (200, serde_json::json!({"a":[1,2]})));
        let (status, page) = get().unwrap();
        assert!(status == 503 && page.is_err());
        assert!(get().unwrap_err().is::<reqwest::Error>(), "a lost connection is not a broken page");
        assert!(get().unwrap_err().to_string().contains("limit"));
        let change = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            generation.fetch_add(1, Ordering::SeqCst);
        });
        assert!(get().unwrap_err().to_string().contains("superseded"));
        change.join().unwrap(); server.join().unwrap();
    }

    #[test]
    fn oversized_metadata_is_rejected_before_buffering() {
        let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", MAX_BODY_BYTES + 1);
        let (url, server) = serve(vec![immediate(response.as_bytes())]);
        let http = Http::new().unwrap();
        assert!(http.send(http.client().get(url)).unwrap_err().to_string().contains("limit"));
        server.join().unwrap();
    }
}
