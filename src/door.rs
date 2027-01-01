//! The way from one agent to the router, with the router's key outside the sandbox. The agent gets an address on this
//! machine and a made-up key. Here the real one takes its place, so nothing that runs in the sandbox can find it.

use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tracing::warn;
use ureq::{
    Agent, Body, SendBody,
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, header},
};
use uuid::Uuid;

use crate::{github::web_config, sandbox::Host};

/// A router and its key.
#[derive(Debug, Clone)]
pub struct Router {
    /// Its address up to the path, as the settings write it.
    pub origin: String,
    pub host: Host,
    pub key: String,
}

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

/// Open until it is dropped.
pub struct Door {
    desk: Arc<Desk>,
    port: u16,
}

struct Desk {
    router: Router,
    made_up: String,
    agent: Agent,
    closed: AtomicBool,
    /// The agent's side of each request that runs, by number.
    running: Mutex<HashMap<u64, TcpStream>>,
}

impl Door {
    pub fn open(router: &Router) -> io::Result<Self> {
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
            made_up: format!("made-up-{}", Uuid::new_v4().simple()),
            agent: config.into(),
            closed: AtomicBool::new(false),
            running: Mutex::default(),
        });
        let inside = desk.clone();
        thread::Builder::new().spawn(move || {
            for (number, stream) in (0..).zip(listener.incoming()) {
                if inside.closed() {
                    return;
                }
                let Some(stream) = stream.ok().and_then(|stream| inside.admit(number, stream)) else {
                    continue;
                };
                let desk = inside.clone();
                let begun = thread::Builder::new().spawn(move || {
                    desk.serve(stream);
                    desk.running().remove(&number);
                });
                // Without a thread for it, this one request fails, and the agent asks again.
                if begun.is_err() {
                    inside.running().remove(&number);
                }
            }
        })?;
        Ok(Self { desk, port })
    }

    /// The same text with this address and the made-up key in place of the router's.
    pub fn disguise(&self, text: &str) -> String {
        let Router { origin, key, .. } = &self.desk.router;
        text.replace(origin, &format!("http://{}:{}", Ipv4Addr::LOCALHOST, self.port))
            .replace(key, &self.desk.made_up)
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
        for (_, stream) in self.running().drain() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.agent.clone().shutdown();
    }

    fn running(&self) -> MutexGuard<'_, HashMap<u64, TcpStream>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nothing if the session is over or too many run, whoever they are from.
    fn admit(&self, number: u64, mut stream: TcpStream) -> Option<TcpStream> {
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
        running.insert(number, other);
        Some(stream)
    }

    /// One request and its answer. Then the connection ends.
    fn serve(&self, mut stream: TcpStream) {
        let answer = stream
            .try_clone()
            .map_err(|_| StatusCode::BAD_REQUEST)
            .and_then(|stream| {
                self.read(Sent {
                    stream,
                    until: Instant::now() + SLOW,
                })
            })
            .and_then(|request| {
                self.agent.run(request).map_err(|error| {
                    // Without the address, which may hold a secret.
                    let kind = matches!(error, ureq::Error::Timeout(_) | ureq::Error::Io(_));
                    warn!(unreachable = kind, "the router gave no answer");
                    StatusCode::BAD_GATEWAY
                })
            });
        // Nobody is left to hear of an answer that can't be given.
        match answer {
            Ok(answer) => drop(self.pass_on(&mut stream, answer)),
            Err(status) => refuse(&mut stream, status),
        }
        let _ = stream.shutdown(Shutdown::Write);
    }

    fn read(&self, mut sent: Sent) -> Result<Request<SendBody<'static>>, StatusCode> {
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
        let router: Uri = self.router.origin.parse().map_err(|_| bad)?;
        let mut target = router.into_parts();
        target.path_and_query = Some(path.clone());
        let target = Uri::from_parts(target).map_err(|_| bad)?;
        let has_body = method != Method::GET && method != Method::HEAD;
        let body = if has_body {
            // It goes on as it comes, so nothing large is kept here.
            SendBody::from_owned_reader(io::Cursor::new(text.split_off(start)).chain(sent).take(length))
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

    /// Puts the real key where the made-up one is, in the fields for keys. A router may say any other field again in its
    /// answer. False if it is nowhere.
    fn show_the_key(&self, headers: &mut HeaderMap) -> bool {
        let mut shown = false;
        for (name, value) in headers.iter_mut() {
            let real = value
                .to_str()
                .ok()
                .filter(|_| *name == header::AUTHORIZATION || name.as_str().ends_with("api-key"))
                .filter(|text| text.contains(&self.made_up))
                .and_then(|text| HeaderValue::from_str(&text.replace(&self.made_up, &self.router.key)).ok());
            if let Some(real) = real {
                *value = real;
                shown = true;
            }
        }
        shown
    }

    /// Takes out of `held` what may go on: with the made-up key in place of the real one, and without an end that could be
    /// the real one's beginning.
    fn hide_the_key(&self, held: &mut Vec<u8>) -> Vec<u8> {
        let key = self.router.key.as_bytes();
        let mut safe = vec![];
        while let Some(at) = held.windows(key.len()).position(|part| part == key) {
            safe.extend_from_slice(&held[..at]);
            safe.extend_from_slice(self.made_up.as_bytes());
            held.drain(..at + key.len());
        }
        let begun = (1..key.len()).rev().find(|&length| held.ends_with(&key[..length]));
        safe.extend(held.drain(..held.len() - begun.unwrap_or(0)));
        safe
    }

    /// Each part goes on as soon as it comes. An answer that breaks off gets no end, so the agent knows.
    fn pass_on(&self, stream: &mut TcpStream, answer: Response<Body>) -> io::Result<()> {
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
        stream.write_all(&self.hide_the_key(&mut text))?;
        let mut body = body.into_reader();
        let (mut part, mut held) = ([0; 16 * 1024], vec![]);
        loop {
            let read = body.read(&mut part)?;
            held.extend_from_slice(&part[..read]);
            let mut safe = self.hide_the_key(&mut held);
            if read == 0 {
                safe.append(&mut held);
            }
            if !safe.is_empty() {
                write!(stream, "{:x}\r\n", safe.len())?;
                safe.extend_from_slice(b"\r\n");
                stream.write_all(&safe)?;
            }
            if read == 0 {
                return stream.write_all(b"0\r\n\r\n");
            }
        }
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
    use std::{
        io::{BufRead, BufReader},
        sync::mpsc,
        time::Instant,
    };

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
            origin: format!("http://localhost:{port}"),
            host: Host {
                name: "localhost".into(),
                port,
            },
            key: KEY.into(),
        });
        (door.unwrap(), heard)
    }

    fn ask(door: &Door, key: &str) -> BufReader<TcpStream> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, door.port)).unwrap();
        stream.set_read_timeout(Some(SLOW)).unwrap();
        write!(
            stream,
            "POST http://127.0.0.1:{}/v1/chat?a=b HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer sk-{key}\r\nX-Job: writer\r\nContent-Length: 5\r\n\r\nhello",
            door.port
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
        let mut answer = ask(&door, &door.disguise(KEY));
        let first = until(&mut answer, "one");
        assert!(first.starts_with("HTTP/1.1 200"), "{first}");
        go.send(()).unwrap();
        until(&mut answer, "two");
        let asked = heard.recv().unwrap().to_lowercase();
        assert!(asked.starts_with("post /v1/chat?a=b "), "{asked}");
        assert!(
            asked.contains("authorization: bearer sk-the-real-key-of-the-router\r\n"),
            "{asked}"
        );
        assert!(asked.contains("x-job: writer\r\n"), "{asked}");
    }

    #[test]
    fn an_answer_that_breaks_off_looks_finished() {
        let (door, _heard) = router(|stream| {
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\none\n").unwrap();
        });
        let mut answer = ask(&door, &door.disguise(KEY));
        let mut text = String::new();
        answer.read_to_string(&mut text).unwrap();
        assert!(text.contains("one\n"), "{text}");
        assert!(!text.ends_with("0\r\n\r\n"), "{text}");
    }

    #[test]
    fn an_agent_sends_the_key_to_another_machine() {
        let (door, heard) = router(|_| {});
        let key = door.disguise(KEY);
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
                "POST {target} HTTP/1.1\r\nX-Api-Key: {key}\r\nContent-Length: 5\r\n\r\nhello"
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
        let mut waits = ask(&door, &door.disguise(KEY));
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
    fn a_router_that_repeats_a_field_tells_the_agent_the_key() {
        let (door, heard) = router(|stream| {
            // The key comes in two parts, and so does something that only begins like it.
            let (start, end) = KEY.split_at(9);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nX-Told: {KEY}\r\nTransfer-Encoding: chunked\r\n\r\n"
            )
            .unwrap();
            for part in ["a ".to_owned() + start, end.to_owned() + " b the-re", "st".to_owned()] {
                write!(stream, "{:x}\r\n{part}\r\n", part.len()).unwrap();
                stream.flush().unwrap();
                thread::sleep(Duration::from_millis(20));
            }
            write!(stream, "0\r\n\r\n").unwrap();
        });
        let made_up = door.disguise(KEY);
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, door.port)).unwrap();
        write!(
            stream,
            "POST /v1 HTTP/1.1\r\nX-Api-Key: {made_up}\r\nX-Request-Id: {made_up}\r\nContent-Length: 5\r\n\r\nhello"
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(
            !answer.contains(KEY) && answer.contains(&format!("x-told: {made_up}\r\n")),
            "{answer}"
        );
        let text: String = answer
            .split("\r\n\r\n")
            .nth(1)
            .unwrap()
            .split("\r\n")
            .skip(1)
            .step_by(2)
            .collect();
        assert_eq!(text, format!("a {made_up} b the-rest"));
        let asked = heard.recv().unwrap().to_lowercase();
        assert!(asked.contains(&format!("x-request-id: {made_up}\r\n")), "{asked}");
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
