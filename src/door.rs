//! The way from one session to the router, with the router's key outside the sandbox. The agent gets an address on this
//! machine and a made-up key. Here the real one takes its place, so nothing that runs in the sandbox can find it.

use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use tracing::warn;
use ureq::{
    Agent, Body, SendBody,
    config::Config,
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, header},
};
use uuid::Uuid;

use crate::{github::web_config, sandbox::Host};

/// How much of a request is read before its text, how long a program may take to send all of it, and how many run at once.
const HEAD: usize = 256 * 1024;
const SLOW: Duration = Duration::from_secs(120);
const MOST: usize = 64;

/// What is between two programs only, and what the other side works out anew.
const OWN: [HeaderName; 9] = [
    header::HOST,
    header::CONNECTION,
    header::CONTENT_LENGTH,
    header::TRANSFER_ENCODING,
    header::ACCEPT_ENCODING,
    header::EXPECT,
    header::TE,
    header::UPGRADE,
    header::PROXY_AUTHORIZATION,
];

/// A router, its key if it has one, and the fields of a request that carry it.
#[derive(Debug, Clone)]
pub struct Router {
    pub address: Uri,
    pub key: Option<String>,
    pub fields: Vec<HeaderName>,
}

/// Open until it is dropped.
pub struct Door {
    /// What the agent gets as the router's address, without a path.
    pub address: String,
    /// What the agent gets as its key.
    pub made_up: String,
    desk: Arc<Desk>,
    port: u16,
}

struct Desk {
    router: Router,
    made_up: String,
    config: Config,
    closed: AtomicBool,
    /// Both sides of each request that runs, by number.
    running: Mutex<HashMap<u64, (TcpStream, Agent)>>,
}

impl Door {
    pub fn open(router: &Router) -> io::Result<Self> {
        let made_up = format!("made-up-{}", Uuid::new_v4().simple());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        // A model may think for as long as it likes. The session has its own limit.
        let config = web_config()
            .timeout_resolve(Some(Duration::from_secs(30)))
            .timeout_connect(Some(Duration::from_secs(30)))
            .max_redirects(0)
            .build();
        let desk = Arc::new(Desk {
            router: router.clone(),
            made_up: made_up.clone(),
            config,
            closed: AtomicBool::new(false),
            running: Mutex::default(),
        });
        let inside = desk.clone();
        thread::Builder::new().spawn(move || {
            for (number, stream) in (0..).zip(listener.incoming()) {
                if inside.closed() {
                    return;
                }
                let Some((stream, agent)) = stream.ok().and_then(|stream| inside.admit(number, stream)) else {
                    continue;
                };
                let desk = inside.clone();
                let begun = thread::Builder::new().spawn(move || {
                    desk.serve(stream, &agent);
                    desk.running().remove(&number);
                });
                // Without a thread for it, this one request fails, and the agent asks again.
                if begun.is_err() {
                    inside.running().remove(&number);
                }
            }
        })?;
        Ok(Self {
            address: format!("http://{}:{port}", Ipv4Addr::LOCALHOST),
            made_up,
            desk,
            port,
        })
    }

    /// Where the agent may go instead of the router.
    pub fn host(&self) -> Host {
        Host {
            name: Ipv4Addr::LOCALHOST.to_string(),
            port: self.port,
        }
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.desk.close();
        // Wakes the thread that waits for the next request.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

impl Desk {
    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Ends each request that runs, on both sides, so that none outlives the session with the key.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for (_, (stream, agent)) in self.running().drain() {
            let _ = stream.shutdown(Shutdown::Both);
            agent.shutdown();
        }
    }

    fn running(&self) -> MutexGuard<'_, HashMap<u64, (TcpStream, Agent)>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nothing if the session is over or too many run, whoever they are from.
    fn admit(&self, number: u64, mut stream: TcpStream) -> Option<(TcpStream, Agent)> {
        let other = stream.try_clone().ok()?;
        let mut running = self.running();
        // Whoever closes comes before this or finds it here.
        if self.closed() {
            return None;
        }
        if running.len() >= MOST {
            drop(running);
            refuse(&mut stream, StatusCode::SERVICE_UNAVAILABLE);
            return None;
        }
        // One of its own, so that one request can end alone.
        let agent = Agent::from(self.config.clone());
        running.insert(number, (other, agent.clone()));
        Some((stream, agent))
    }

    /// One request and its answer. Then the connection ends.
    fn serve(&self, mut stream: TcpStream, agent: &Agent) {
        let (all, sent) = mpsc::channel();
        let answer = stream
            .try_clone()
            .map_err(|_| StatusCode::BAD_REQUEST)
            .and_then(|stream| {
                let until = Instant::now() + SLOW;
                self.read(Sent { stream, until }, all)
            })
            .and_then(|request| {
                let router = agent.clone();
                let pi = stream.try_clone().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                let watch = thread::Builder::new().spawn(move || end_with(pi, &sent, router));
                watch.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                agent.run(request).map_err(|error| {
                    // Without the address, which may hold a secret.
                    let kind = matches!(error, ureq::Error::Timeout(_) | ureq::Error::Io(_));
                    warn!(unreachable = kind, "the router gave no answer");
                    StatusCode::BAD_GATEWAY
                })
            })
            .and_then(|answer| {
                let fields = |name| answer.headers().get_all(name).iter().map(HeaderValue::as_bytes);
                let sized = if answer.headers().contains_key(header::TRANSFER_ENCODING) {
                    fields(header::TRANSFER_ENCODING).all(|how| how.eq_ignore_ascii_case(b"chunked"))
                } else {
                    fields(header::CONTENT_LENGTH)
                        .any(|length| str::from_utf8(length).is_ok_and(|length| length.parse::<u64>().is_ok()))
                };
                if sized || [StatusCode::NO_CONTENT, StatusCode::NOT_MODIFIED].contains(&answer.status()) {
                    return Ok(answer);
                }
                // Such an answer ends when its connection does, so nobody could tell half of it from all of it.
                warn!("the router's answer says neither its length nor that it comes in chunks");
                Err(StatusCode::BAD_GATEWAY)
            });
        // Nobody is left to hear of an answer that can't be given.
        match answer {
            Ok(answer) => drop(pass_on(&mut stream, answer)),
            Err(status) => refuse(&mut stream, status),
        }
        // This also wakes the thread that watches for its end.
        let _ = stream.shutdown(Shutdown::Both);
    }

    /// Drops `all` once the whole request is here.
    fn read(&self, mut sent: Sent, all: Sender<()>) -> Result<Request<SendBody<'static>>, StatusCode> {
        let bad = StatusCode::BAD_REQUEST;
        let mut text = Vec::new();
        let (method, path, mut headers, start) = loop {
            let mut fields = [httparse::EMPTY_HEADER; 128];
            let mut head = httparse::Request::new(&mut fields);
            if let httparse::Status::Complete(start) = head.parse(&text).map_err(|_| bad)? {
                let method = head
                    .method
                    .and_then(|method| method.parse::<Method>().ok())
                    .ok_or(bad)?;
                let path = head.path.ok_or(bad)?.to_owned();
                let mut headers = HeaderMap::new();
                for field in head.headers.iter() {
                    let name = HeaderName::from_bytes(field.name.as_bytes()).map_err(|_| bad)?;
                    headers.append(name, HeaderValue::from_bytes(field.value).map_err(|_| bad)?);
                }
                break (method, path, headers, start);
            }
            if text.len() > HEAD {
                return Err(bad);
            }
            let mut part = [0; 16 * 1024];
            let read = sent.read(&mut part).map_err(|_| StatusCode::REQUEST_TIMEOUT)?;
            text.extend_from_slice(&part[..read]);
        };
        // Any program on this machine can knock here.
        if !self.show_the_key(&mut headers) {
            return Err(StatusCode::FORBIDDEN);
        }
        if headers.contains_key(header::TRANSFER_ENCODING) {
            return Err(StatusCode::LENGTH_REQUIRED);
        }
        let length = match headers.get(header::CONTENT_LENGTH) {
            Some(length) => length.to_str().ok().and_then(|length| length.parse().ok()).ok_or(bad)?,
            None => 0,
        };
        for name in &OWN {
            headers.remove(name);
        }
        // Packed, a stream would wait until there is enough to pack.
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        // A program that goes through a proxy names the whole address.
        let asked: Uri = path.parse().map_err(|_| bad)?;
        // Only the path is the agent's to choose. Where it goes is not.
        let path = asked
            .path_and_query()
            .filter(|path| path.as_str().starts_with('/'))
            .ok_or(bad)?;
        let mut target = self.router.address.clone().into_parts();
        target.path_and_query = Some(path.clone());
        let target = Uri::from_parts(target).map_err(|_| bad)?;
        let has_body = method != Method::GET && method != Method::HEAD;
        let body = if has_body {
            // It goes on as it comes, so nothing large is kept here.
            SendBody::from_owned_reader(Text {
                begun: io::Cursor::new(text.split_off(start)),
                sent,
                left: length,
                all: (length > 0).then_some(all),
            })
        } else {
            SendBody::none()
        };
        let mut request = Request::builder()
            .method(method)
            .uri(target)
            .body(body)
            .map_err(|_| bad)?;
        if has_body {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        *request.headers_mut() = headers;
        Ok(request)
    }

    /// Puts the real key where the made-up one is. False if none of the fields has it.
    fn show_the_key(&self, headers: &mut HeaderMap) -> bool {
        let mut shown = false;
        for field in &self.router.fields {
            let sent = headers.get(field).and_then(|value| value.to_str().ok());
            let Some(sent) = sent.filter(|text| text.contains(&self.made_up)) else {
                continue;
            };
            let real = self.router.key.as_ref().map(|key| sent.replace(&self.made_up, key));
            headers.remove(field);
            if let Some(real) = real.and_then(|real| real.parse().ok()) {
                headers.insert(field, real);
            }
            shown = true;
        }
        shown
    }
}

/// Each part goes on as soon as it comes. An answer that breaks off gets no end, so the agent knows.
fn pass_on(stream: &mut TcpStream, answer: Response<Body>) -> io::Result<()> {
    let (head, body) = answer.into_parts();
    let mut text = format!(
        "HTTP/1.1 {}\r\nconnection: close\r\ntransfer-encoding: chunked\r\n",
        head.status
    )
    .into_bytes();
    for (name, value) in head.headers.iter().filter(|(name, _)| !OWN.contains(name)) {
        text.extend_from_slice(name.as_str().as_bytes());
        text.extend_from_slice(b": ");
        text.extend_from_slice(value.as_bytes());
        text.extend_from_slice(b"\r\n");
    }
    text.extend_from_slice(b"\r\n");
    stream.write_all(&text)?;
    let mut body = body.into_reader();
    let mut part = [0; 16 * 1024];
    loop {
        let read = body.read(&mut part)?;
        let mut chunk = format!("{read:x}\r\n").into_bytes();
        chunk.extend_from_slice(&part[..read]);
        chunk.extend_from_slice(b"\r\n");
        stream.write_all(&chunk)?;
        if read == 0 {
            return Ok(());
        }
    }
}

/// Ends a request at the router when Pi is gone, as web servers do. Else an answer that nobody reads is still paid for.
fn end_with(mut pi: TcpStream, sent: &Receiver<()>, router: Agent) {
    // Until then, the request itself ends without Pi.
    let _ = sent.recv();
    // Nothing more belongs to this request. The end of the answer ends this too.
    if pi.set_read_timeout(None).is_ok() {
        let _ = io::copy(&mut pi, &mut io::sink());
    }
    router.shutdown();
}

/// The text of a request: what came with its head, and then the rest.
struct Text {
    begun: io::Cursor<Vec<u8>>,
    sent: Sent,
    left: u64,
    /// Here until the last of it is read.
    all: Option<Sender<()>>,
}

impl Read for Text {
    fn read(&mut self, part: &mut [u8]) -> io::Result<usize> {
        let most = part.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let part = &mut part[..most];
        let read = match self.begun.read(part)? {
            0 => self.sent.read(part)?,
            read => read,
        };
        self.left -= read as u64;
        if self.left == 0 {
            self.all = None;
        }
        Ok(read)
    }
}

/// What an agent sends. All of it has to be here in time, so an end of it that comes too early is an error.
struct Sent {
    stream: TcpStream,
    until: Instant,
}

impl Read for Sent {
    fn read(&mut self, part: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        match self.stream.read(part)? {
            0 if !part.is_empty() => Err(io::ErrorKind::UnexpectedEof.into()),
            read => Ok(read),
        }
    }
}

fn refuse(stream: &mut TcpStream, status: StatusCode) {
    // Nobody is left to hear it if this fails.
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
    );
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    const KEY: &str = "the-real-key-of-the-router";

    fn more(stream: &mut TcpStream, text: &mut Vec<u8>) -> io::Result<usize> {
        let mut part = [0; 1024];
        let read = stream.read(&mut part)?;
        text.extend_from_slice(&part[..read]);
        Ok(read)
    }

    /// A router that says what it was sent, and answers with what `say` writes.
    fn router(say: impl FnOnce(&mut TcpStream) + Send + 'static) -> (Door, mpsc::Receiver<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (send, heard) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut text = vec![];
            while !text.ends_with(b"hello") {
                assert_ne!(more(&mut stream, &mut text).unwrap(), 0);
            }
            send.send(String::from_utf8(text).unwrap()).unwrap();
            say(&mut stream);
        });
        let door = Door::open(&Router {
            address: format!("http://localhost:{port}/v1").parse().unwrap(),
            key: Some(KEY.into()),
            fields: vec![header::AUTHORIZATION, HeaderName::from_static("x-key")],
        });
        (door.unwrap(), heard)
    }

    fn ask(door: &Door, key: &str) -> BufReader<TcpStream> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, door.port)).unwrap();
        stream.set_read_timeout(Some(SLOW)).unwrap();
        write!(
            stream,
            "POST {}/v1/chat?a=b HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {key}\r\nX-Job: writer\r\nContent-Length: 5\r\n\r\nhello",
            door.address
        )
        .unwrap();
        BufReader::new(stream)
    }

    fn until(stream: &mut impl BufRead, end: &str) -> String {
        let mut text = String::new();
        while !text.contains(end) {
            assert_ne!(stream.read_line(&mut text).unwrap(), 0, "{text}");
        }
        text
    }

    #[test]
    fn a_long_answer_comes_all_at_once_at_its_end() {
        let (go, wait) = mpsc::channel::<()>();
        let (door, heard) = router(move |stream| {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\none\n\r\n"
            )
            .unwrap();
            wait.recv().unwrap();
            write!(stream, "4\r\ntwo\n\r\n0\r\n\r\n").unwrap();
        });
        let mut answer = ask(&door, &door.made_up);
        let first = until(&mut answer, "one");
        assert!(first.starts_with("HTTP/1.1 200"), "{first}");
        go.send(()).unwrap();
        until(&mut answer, "two");
        let asked = heard.recv().unwrap().to_lowercase();
        assert!(asked.starts_with("post /v1/chat?a=b "), "{asked}");
        assert!(
            asked.contains("authorization: bearer the-real-key-of-the-router\r\n"),
            "{asked}"
        );
        assert!(asked.contains("x-job: writer\r\n"), "{asked}");
    }

    #[test]
    fn an_answer_that_breaks_off_looks_finished() {
        let (door, _heard) = router(|stream| {
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\none\n").unwrap();
        });
        let mut answer = ask(&door, &door.made_up);
        let mut text = String::new();
        answer.read_to_string(&mut text).unwrap();
        assert!(text.contains("one\n"), "{text}");
        assert!(!text.ends_with("0\r\n\r\n"), "{text}");
    }

    #[test]
    fn an_agent_sends_the_key_to_another_machine() {
        let (door, heard) = router(|_| {});
        let key = &door.made_up;
        for target in [
            "@example.com/v1",
            ".example.com/v1",
            ":1@example.com/",
            "example.com:443",
            "*",
        ] {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, door.port)).unwrap();
            write!(
                stream,
                "POST {target} HTTP/1.1\r\nAuthorization: Bearer {key}\r\nContent-Length: 5\r\n\r\nhello"
            )
            .unwrap();
            let refused = until(&mut BufReader::new(stream), "\r\n");
            assert!(refused.starts_with("HTTP/1.1 400"), "{target}: {refused}");
        }
        assert!(heard.try_recv().is_err());
    }

    #[test]
    fn a_request_goes_on_with_the_key_after_its_session() {
        let (send, ended) = mpsc::channel();
        let (door, heard) = router(move |stream| {
            // It never answers, and hears whether the other side is still there.
            stream.set_read_timeout(Some(SLOW)).unwrap();
            send.send(more(stream, &mut vec![])).unwrap();
        });
        let mut waits = ask(&door, &door.made_up);
        heard.recv().unwrap();
        // Another one that is still being sent.
        let mut half = TcpStream::connect((Ipv4Addr::LOCALHOST, door.port)).unwrap();
        half.write_all(b"POST /v1 HTTP/1.1\r\n").unwrap();
        let (desk, began) = (door.desk.clone(), Instant::now());
        while desk.running().len() < 2 {
            thread::yield_now();
        }
        drop(door);
        assert_eq!(ended.recv().unwrap().unwrap(), 0);
        for stream in [waits.get_mut(), &mut half] {
            let mut rest = vec![];
            let _ = stream.read_to_end(&mut rest);
            assert!(!rest.starts_with(b"HTTP/1.1 200"));
        }
        assert!(began.elapsed() < SLOW / 2);
    }

    #[test]
    fn an_answer_without_a_length_looks_whole() {
        for field in [
            "",
            "Transfer-Encoding: gzip\r\n",
            "Transfer-Encoding: chunked, gzip\r\n",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: gzip\r\n",
        ] {
            let (door, _heard) = router(move |stream| {
                write!(stream, "HTTP/1.1 200 OK\r\n{field}\r\none\n").unwrap();
            });
            let mut text = String::new();
            ask(&door, &door.made_up).read_to_string(&mut text).unwrap();
            assert!(text.starts_with("HTTP/1.1 502") && !text.contains("one"), "{text}");
        }
    }

    #[test]
    fn a_request_is_paid_for_after_pi_gave_it_up() {
        let (send, ended) = mpsc::channel();
        let (door, heard) = router(move |stream| {
            stream.set_read_timeout(Some(SLOW)).unwrap();
            send.send(more(stream, &mut vec![])).unwrap();
        });
        let (mut waits, began) = (ask(&door, &door.made_up), Instant::now());
        heard.recv().unwrap();
        // What comes after the request hides no end.
        waits.get_mut().write_all(b"GET /v1 HTTP/1.1\r\n").unwrap();
        drop(waits);
        assert_eq!(ended.recv().unwrap().unwrap(), 0);
        assert!(began.elapsed() < SLOW / 2);
    }

    #[test]
    fn requests_that_never_end_take_every_thread() {
        let (door, _heard) = router(|_| {});
        let connect = || TcpStream::connect((Ipv4Addr::LOCALHOST, door.port)).unwrap();
        let mut waiting: Vec<_> = (0..MOST).map(|_| connect()).collect();
        while door.desk.running().len() < MOST {
            thread::yield_now();
        }
        let refused = until(&mut BufReader::new(connect()), "\r\n");
        assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
        waiting.pop();
        while door.desk.running().len() == MOST {
            thread::yield_now();
        }
        let heard = until(&mut ask(&door, "a-guess"), "\r\n");
        assert!(heard.starts_with("HTTP/1.1 403"), "{heard}");
    }

    #[test]
    fn a_program_that_sends_a_little_at_a_time_is_heard_for_ever() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut side = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        side.write_all(b"ab").unwrap();
        let (stream, _) = listener.accept().unwrap();
        let mut sent = Sent {
            stream,
            until: Instant::now() + SLOW,
        };
        assert_eq!(sent.read(&mut [0]).unwrap(), 1);
        sent.until = Instant::now();
        assert!(sent.read(&mut [0]).is_err());
    }

    #[test]
    fn any_program_on_this_machine_uses_the_router() {
        let (door, heard) = router(|_| {});
        let refused = until(&mut ask(&door, "a-guess"), "\r\n");
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        assert!(heard.try_recv().is_err());
    }
}
