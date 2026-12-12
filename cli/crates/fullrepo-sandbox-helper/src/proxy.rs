//! The egress bridge inside a workspace that has no network: an HTTP `CONNECT` proxy on the
//! container's loopback whose connections travel as frames over standard input and output to the
//! runner. The runner decides every connection (allowed hosts, public addresses, byte budget); this
//! side only parses the request and carries bytes. It lives as long as one execution.

use crate::frame::{Frame, Kind, MAX_PAYLOAD};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};

const MAX_CONNECTIONS: usize = 32;
const MAX_HEAD: usize = 8 * 1024;
const OPEN_SECONDS: u64 = 40;

enum Event {
    Opened,
    Refused(String),
    Data(Vec<u8>),
    Close,
}

type Connections = Arc<Mutex<HashMap<u32, mpsc::Sender<Event>>>>;
type Out = Arc<Mutex<io::Stdout>>;

fn send(out: &Out, frame: Frame) -> io::Result<()> {
    let mut out = out.lock().unwrap_or_else(|error| error.into_inner());
    frame.write(&mut *out)
}

/// The target of `CONNECT host:port HTTP/1.x`, or the answer for anything else.
pub fn target(head: &str) -> Result<String, &'static str> {
    let line = head.lines().next().unwrap_or_default();
    let mut words = line.split(' ');
    match (words.next(), words.next(), words.next()) {
        (Some("CONNECT"), Some(target), Some(version))
            if version.starts_with("HTTP/1.") && target.len() <= 300 && target.contains(':') =>
        {
            Ok(target.to_owned())
        }
        (Some("CONNECT"), ..) => Err("HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        _ => Err("HTTP/1.1 405 Method Not Allowed\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nOnly HTTPS (CONNECT) to allowed package registries passes through this workspace's network policy.\n"),
    }
}

fn client(stream: TcpStream, id: u32, out: Out, connections: Connections) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(OPEN_SECONDS)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") && head.len() < MAX_HEAD {
        match reader.read_line(&mut head) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
    let target = match target(&head) {
        Ok(target) => target,
        Err(answer) => {
            let _ = writer.write_all(answer.as_bytes());
            return;
        }
    };
    let (sender, events) = mpsc::channel();
    lock(&connections).insert(id, sender);
    let finish = |connections: &Connections| {
        lock(connections).remove(&id);
    };
    if send(&out, Frame::new(Kind::Open, id, target.into_bytes())).is_err() {
        return finish(&connections);
    }
    match events.recv_timeout(Duration::from_secs(OPEN_SECONDS)) {
        Ok(Event::Opened) => {
            if writer
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .is_err()
            {
                let _ = send(&out, Frame::new(Kind::Close, id, vec![]));
                return finish(&connections);
            }
        }
        Ok(Event::Refused(reason)) => {
            let body = format!("{reason}\n");
            let _ = write!(
                writer,
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            return finish(&connections);
        }
        _ => {
            let _ = writer.write_all(b"HTTP/1.1 504 Gateway Timeout\r\nConnection: close\r\n\r\n");
            let _ = send(&out, Frame::new(Kind::Close, id, vec![]));
            return finish(&connections);
        }
    }
    let _ = reader.get_ref().set_read_timeout(None);
    // From the remote side to the program.
    let downstream = std::thread::spawn(move || {
        for event in events {
            match event {
                Event::Data(bytes) => {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                }
                Event::Close => break,
                _ => {}
            }
        }
        let _ = writer.shutdown(Shutdown::Both);
    });
    // From the program to the remote side; bytes it sent after the request head come first.
    let mut buffer = reader.buffer().to_vec();
    let mut reader = reader.into_inner();
    loop {
        if !buffer.is_empty() && send(&out, Frame::new(Kind::Data, id, buffer.clone())).is_err() {
            break;
        }
        buffer.resize(MAX_PAYLOAD, 0);
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(size) => buffer.truncate(size),
        }
    }
    let _ = send(&out, Frame::new(Kind::Close, id, vec![]));
    finish(&connections);
    let _ = reader.shutdown(Shutdown::Both);
    let _ = downstream.join();
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Serves until standard input ends, which is when the runner stops the bridge.
pub fn run() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let out: Out = Arc::new(Mutex::new(io::stdout()));
    let port = listener.local_addr()?.port();
    send(
        &out,
        Frame::new(Kind::Ready, 0, port.to_be_bytes().to_vec()),
    )?;
    let connections: Connections = Arc::default();
    std::thread::spawn({
        let connections = connections.clone();
        move || {
            let mut input = io::stdin().lock();
            while let Ok(Some(frame)) = Frame::read(&mut input) {
                let event = match frame.kind {
                    Kind::Opened => Event::Opened,
                    Kind::Refused => Event::Refused(String::from_utf8_lossy(&frame.payload).into()),
                    Kind::Data => Event::Data(frame.payload),
                    Kind::Close => Event::Close,
                    _ => continue,
                };
                if let Some(sender) = lock(&connections).get(&frame.connection) {
                    let _ = sender.send(event);
                }
            }
            std::process::exit(0);
        }
    });
    let next = AtomicU32::new(1);
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        if lock(&connections).len() >= MAX_CONNECTIONS {
            let _ =
                stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\n");
            continue;
        }
        let id = next.fetch_add(1, Ordering::Relaxed);
        let (out, connections) = (out.clone(), connections.clone());
        std::thread::spawn(move || client(stream, id, out, connections));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::target;

    #[test]
    fn only_connect_requests_name_a_target() {
        assert_eq!(
            target("CONNECT pypi.org:443 HTTP/1.1\r\nHost: pypi.org:443\r\n\r\n"),
            Ok("pypi.org:443".into())
        );
        assert!(target("GET http://pypi.org/ HTTP/1.1\r\n\r\n")
            .unwrap_err()
            .contains("405"));
        assert!(target("CONNECT pypi.org HTTP/1.1\r\n\r\n")
            .unwrap_err()
            .contains("400"));
        assert!(target("CONNECT a:1 SPDY/3\r\n\r\n")
            .unwrap_err()
            .contains("400"));
    }
}
