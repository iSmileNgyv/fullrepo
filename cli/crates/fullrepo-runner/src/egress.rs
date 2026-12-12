//! Network access of one execution under the `registries` policy.
//!
//! The workspace container keeps `--network=none`. For an execution that asks for the network, the
//! runner starts `fullrepo-helper proxy` inside it: an HTTP `CONNECT` proxy on the container's
//! loopback whose connections arrive here as frames over that `docker exec`'s standard streams. The
//! runner decides each one:
//!
//! - HTTPS (port 443) to a host of the owner's `egress_hosts`, named, never an address literal;
//! - the name is resolved once, here, and every address must be public and none of this runner
//!   host's own; the connection goes to an address that was checked, so a second answer of the DNS
//!   (rebinding) never reaches a socket;
//! - before anything is connected, the workspace's first bytes must be a TLS ClientHello whose
//!   server name is that host: no other protocol, and no other site of the same CDN behind an
//!   allowed name. TLS stays end to end: the runner never sees plain text or holds a certificate,
//!   so the program in the workspace validates the registry's certificate itself;
//! - the execution's byte budget and a limit of connections.
//!
//! A redirect to another host is a new `CONNECT`, decided the same way. When the execution ends the
//! bridge ends, and with it every connection.

use crate::identity::Policy;
use fullrepo_sandbox_helper::frame::{Frame, Kind, MAX_PAYLOAD};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::{Child, ChildStdout},
    sync::mpsc,
    task::JoinSet,
};

const PORT: u16 = 443;
const MAX_CONNECTIONS: usize = 32;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// A ClientHello larger than this is refused.
const MAX_HELLO: usize = 16 * 1024;

/// `pypi.org` or `*.crates.io`: letters, digits, hyphens and dots.
pub fn valid_pattern(pattern: &str) -> bool {
    let name = pattern.strip_prefix("*.").unwrap_or(pattern);
    !name.is_empty()
        && name.len() <= 253
        && name.contains('.')
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        && !name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
}

/// Whether `host` is one of `patterns`; `*.example.org` covers names below it, not itself.
pub fn host_allowed(patterns: &[String], host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    patterns.iter().any(|pattern| {
        let pattern = pattern.to_ascii_lowercase();
        match pattern.strip_prefix("*.") {
            Some(suffix) => host
                .strip_suffix(suffix)
                .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
            None => host == pattern,
        }
    })
}

/// Addresses on the public internet: not loopback, private, link-local (cloud metadata),
/// shared, reserved, documentation, multicast or an IPv4 address in IPv6 clothing.
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_v4(mapped);
            }
            let first = ip.segments()[0];
            // Global unicast 2000::/3, without documentation (2001:db8::/32), the IPv4
            // translation prefixes (64:ff9b::/96 is outside 2000::/3 anyway), 6to4 (2002::/16,
            // which embeds IPv4 addresses) and Teredo (2001::/32).
            (0x2000..=0x3fff).contains(&first)
                && !(first == 0x2001 && ip.segments()[1] == 0x0db8)
                && first != 0x2002
                && !(first == 0x2001 && ip.segments()[1] == 0)
                && ip != Ipv6Addr::UNSPECIFIED
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // shared address space
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..20).contains(&b)) // benchmarking
        || a >= 240)
}

/// Host and port of a `CONNECT` target, refusing address literals: the allowlist names hosts.
fn split_target(target: &str) -> Result<(String, u16), String> {
    let (host, port) = target
        .rsplit_once(':')
        .ok_or_else(|| "not host:port".to_owned())?;
    let port: u16 = port.parse().map_err(|_| "invalid port".to_owned())?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.parse::<IpAddr>().is_ok() {
        return Err("addresses are not allowed, only host names".into());
    }
    Ok((host.to_ascii_lowercase(), port))
}

/// Addresses of this host's interfaces: a public name pointing back at the runner host would
/// otherwise reach its own services.
pub fn local_addresses() -> HashSet<IpAddr> {
    let mut found = HashSet::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, which is walked read-only and released with freeifaddrs.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return found;
        }
        let mut item = list;
        while !item.is_null() {
            let address = (*item).ifa_addr;
            if !address.is_null() {
                match i32::from((*address).sa_family) {
                    libc::AF_INET => {
                        let v4 = &*(address as *const libc::sockaddr_in);
                        found.insert(IpAddr::V4(Ipv4Addr::from(u32::from_be(v4.sin_addr.s_addr))));
                    }
                    libc::AF_INET6 => {
                        let v6 = &*(address as *const libc::sockaddr_in6);
                        found.insert(IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.s6_addr)));
                    }
                    _ => {}
                }
            }
            item = (*item).ifa_next;
        }
        libc::freeifaddrs(list);
    }
    found
}

/// The address to connect to, resolved once by the system resolver, or why not.
pub async fn decide(
    policy: &Policy,
    local: &HashSet<IpAddr>,
    target: &str,
) -> Result<(String, SocketAddr), String> {
    decide_with(policy, local, target, |host, port| async move {
        tokio::net::lookup_host((host.as_str(), port))
            .await
            .map(Iterator::collect)
    })
    .await
}

/// [`decide`] with a given resolver. The returned address is one that was checked; nothing
/// resolves the name again.
pub async fn decide_with<F, Fut>(
    policy: &Policy,
    local: &HashSet<IpAddr>,
    target: &str,
    resolve: F,
) -> Result<(String, SocketAddr), String>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let (host, port) = split_target(target)?;
    if port != PORT {
        return Err(format!("only port {PORT} (HTTPS) is allowed"));
    }
    if !host_allowed(&policy.egress_hosts, &host) {
        return Err(format!(
            "{host} is not an allowed host of this runner's network policy"
        ));
    }
    let addresses = tokio::time::timeout(CONNECT_TIMEOUT, resolve(host.clone(), port))
        .await
        .map_err(|_| format!("{host} did not resolve in time"))?
        .map_err(|error| format!("{host} does not resolve: {error}"))?;
    if addresses.is_empty() {
        return Err(format!("{host} has no address"));
    }
    if let Some(private) = addresses.iter().find(|address| !public(address.ip())) {
        return Err(format!(
            "{host} resolves to a non-public address ({})",
            private.ip()
        ));
    }
    if let Some(own) = addresses.iter().find(|address| {
        local.contains(&address.ip())
            || match address.ip() {
                IpAddr::V6(ip) => ip
                    .to_ipv4_mapped()
                    .is_some_and(|ip| local.contains(&IpAddr::V4(ip))),
                IpAddr::V4(_) => false,
            }
    }) {
        return Err(format!(
            "{host} resolves to an address of this runner host ({})",
            own.ip()
        ));
    }
    Ok((host, addresses[0]))
}

/// What the first bytes of a tunnel are.
#[derive(Debug, PartialEq, Eq)]
pub enum Hello {
    /// More bytes are needed.
    Incomplete,
    /// Not a TLS ClientHello.
    NotTls,
    /// A ClientHello with this server name (lower case), if any.
    ServerName(Option<String>),
}

/// Reads the TLS ClientHello at the start of `bytes`, reassembled from several records if needed.
pub fn client_hello(bytes: &[u8]) -> Hello {
    let mut handshake = Vec::new();
    let mut rest = bytes;
    loop {
        if rest.len() < 5 {
            return if rest.is_empty() || rest[0] == 0x16 {
                Hello::Incomplete
            } else {
                Hello::NotTls
            };
        }
        if rest[0] != 0x16 || rest[1] != 0x03 {
            return Hello::NotTls;
        }
        let length = usize::from(u16::from_be_bytes([rest[3], rest[4]]));
        if length == 0 || length > MAX_HELLO {
            return Hello::NotTls;
        }
        if rest.len() < 5 + length {
            return Hello::Incomplete;
        }
        handshake.extend_from_slice(&rest[5..5 + length]);
        rest = &rest[5 + length..];
        if handshake.len() >= 4 {
            if handshake[0] != 0x01 {
                return Hello::NotTls;
            }
            let size = (usize::from(handshake[1]) << 16)
                | (usize::from(handshake[2]) << 8)
                | usize::from(handshake[3]);
            if size > MAX_HELLO {
                return Hello::NotTls;
            }
            if handshake.len() >= 4 + size {
                return parse_hello(&handshake[4..4 + size])
                    .map_or(Hello::NotTls, Hello::ServerName);
            }
        }
    }
}

fn parse_hello(body: &[u8]) -> Option<Option<String>> {
    let mut at = 2 + 32; // version, random
    let skip = |at: &mut usize, width: usize| -> Option<()> {
        let field = body.get(*at..*at + width)?;
        let length = field
            .iter()
            .fold(0usize, |sum, byte| (sum << 8) | usize::from(*byte));
        *at += width + length;
        (*at <= body.len()).then_some(())
    };
    skip(&mut at, 1)?; // session id
    skip(&mut at, 2)?; // cipher suites
    skip(&mut at, 1)?; // compression methods
    if at == body.len() {
        return Some(None);
    }
    let end = at + 2 + usize::from(u16::from_be_bytes(body.get(at..at + 2)?.try_into().ok()?));
    at += 2;
    while at + 4 <= end.min(body.len()) {
        let kind = u16::from_be_bytes(body[at..at + 2].try_into().ok()?);
        let length = usize::from(u16::from_be_bytes(body[at + 2..at + 4].try_into().ok()?));
        let data = body.get(at + 4..at + 4 + length)?;
        if kind == 0 {
            // server_name: list length, then entries of type, length, name.
            let mut entry = 2;
            while entry + 3 <= data.len() {
                let size = usize::from(u16::from_be_bytes([data[entry + 1], data[entry + 2]]));
                let name = data.get(entry + 3..entry + 3 + size)?;
                if data[entry] == 0 {
                    let name = std::str::from_utf8(name).ok()?;
                    return Some(Some(name.trim_end_matches('.').to_ascii_lowercase()));
                }
                entry += 3 + size;
            }
            return None;
        }
        at += 4 + length;
    }
    Some(None)
}

/// What one execution's network access did, for its result.
#[derive(Default)]
pub struct Usage {
    pub connections: AtomicU64,
    pub refused: AtomicU64,
    pub bytes: AtomicU64,
}

/// The running bridge; dropping it ends every connection.
pub struct Bridge {
    pub port: u16,
    pub usage: Arc<Usage>,
    tasks: JoinSet<()>,
    _child: Child,
}

impl Bridge {
    /// Takes over a started `fullrepo-helper proxy`; `note` receives lines for the execution's log.
    pub async fn start(
        mut child: Child,
        policy: Policy,
        note: mpsc::UnboundedSender<String>,
    ) -> Result<Self, String> {
        let mut stdout = child.stdout.take().ok_or("no output")?;
        let stdin = child.stdin.take().ok_or("no input")?;
        let ready = tokio::time::timeout(CONNECT_TIMEOUT, read_frame(&mut stdout))
            .await
            .map_err(|_| "the network bridge did not start".to_owned())?
            .map_err(|error| format!("the network bridge did not start: {error}"))?;
        let port = match ready {
            Some(frame) if frame.kind == Kind::Ready && frame.payload.len() == 2 => {
                u16::from_be_bytes([frame.payload[0], frame.payload[1]])
            }
            _ => return Err("the network bridge did not start".into()),
        };
        let usage = Arc::new(Usage::default());
        let (outgoing, mut queue) = mpsc::channel::<Frame>(256);
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let mut stdin = stdin;
            while let Some(frame) = queue.recv().await {
                if stdin.write_all(&frame.encode()).await.is_err() {
                    break;
                }
            }
        });
        tasks.spawn(serve(stdout, outgoing, policy, usage.clone(), note));
        Ok(Self {
            port,
            usage,
            tasks,
            _child: child,
        })
    }

    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.tasks.abort_all();
    }
}

async fn read_frame(stdout: &mut ChildStdout) -> std::io::Result<Option<Frame>> {
    let mut head = [0u8; 9];
    match stdout.read_exact(&mut head).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let (kind, connection, length) = Frame::head(&head)?;
    let mut payload = vec![0; length];
    stdout.read_exact(&mut payload).await?;
    Ok(Some(Frame::new(kind, connection, payload)))
}

type Connections = Arc<Mutex<HashMap<u32, mpsc::Sender<Option<Vec<u8>>>>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Reads the helper's frames and runs one task per connection.
async fn serve(
    mut stdout: ChildStdout,
    outgoing: mpsc::Sender<Frame>,
    policy: Policy,
    usage: Arc<Usage>,
    note: mpsc::UnboundedSender<String>,
) {
    let policy = Arc::new(policy);
    let local = Arc::new(local_addresses());
    let connections: Connections = Arc::default();
    let announced = Arc::new(Mutex::new(HashSet::<String>::new()));
    let mut tasks = JoinSet::new();
    while let Ok(Some(frame)) = read_frame(&mut stdout).await {
        match frame.kind {
            Kind::Open => {
                let target = String::from_utf8_lossy(&frame.payload).into_owned();
                if lock(&connections).len() >= MAX_CONNECTIONS {
                    let _ = outgoing
                        .send(Frame::new(
                            Kind::Refused,
                            frame.connection,
                            "too many connections",
                        ))
                        .await;
                    continue;
                }
                let (sender, receiver) = mpsc::channel(64);
                lock(&connections).insert(frame.connection, sender);
                tasks.spawn(connection(
                    frame.connection,
                    target,
                    receiver,
                    Context {
                        outgoing: outgoing.clone(),
                        policy: policy.clone(),
                        local: local.clone(),
                        usage: usage.clone(),
                        note: note.clone(),
                        connections: connections.clone(),
                        announced: announced.clone(),
                    },
                ));
            }
            Kind::Data | Kind::Close => {
                let sender = lock(&connections).get(&frame.connection).cloned();
                if let Some(sender) = sender {
                    let data = (frame.kind == Kind::Data).then_some(frame.payload);
                    let _ = sender.send(data).await;
                }
            }
            _ => {}
        }
    }
    tasks.abort_all();
}

struct Context {
    outgoing: mpsc::Sender<Frame>,
    policy: Arc<Policy>,
    local: Arc<HashSet<IpAddr>>,
    usage: Arc<Usage>,
    note: mpsc::UnboundedSender<String>,
    connections: Connections,
    announced: Arc<Mutex<HashSet<String>>>,
}

impl Context {
    /// Takes bytes from the budget; false (nothing taken, nothing forwarded) once it would be
    /// exceeded. `bytes` counts only what was forwarded.
    fn spend(&self, bytes: usize) -> bool {
        let budget = self.policy.egress_bytes;
        let mut used = self.usage.bytes.load(Ordering::Relaxed);
        let taken = loop {
            match used
                .checked_add(bytes as u64)
                .filter(|total| *total <= budget)
            {
                None => break false,
                Some(total) => match self.usage.bytes.compare_exchange_weak(
                    used,
                    total,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break true,
                    Err(current) => used = current,
                },
            }
        };
        if !taken && lock(&self.announced).insert("\0budget".into()) {
            let _ = self.note.send(format!(
                "[fullrepo network] stopped: the execution used its {budget} bytes of network transfer\n"
            ));
        }
        taken
    }
}

impl Context {
    async fn refuse(&self, id: u32, target: &str, reason: String, answered: bool) {
        self.usage.refused.fetch_add(1, Ordering::Relaxed);
        let _ = self
            .note
            .send(format!("[fullrepo network] refused {target}: {reason}\n"));
        let frame = if answered {
            Frame::new(Kind::Close, id, vec![])
        } else {
            Frame::new(Kind::Refused, id, reason.into_bytes())
        };
        let _ = self.outgoing.send(frame).await;
        lock(&self.connections).remove(&id);
    }
}

/// The workspace's first bytes until a whole ClientHello is there.
async fn first_bytes(
    from_workspace: &mut mpsc::Receiver<Option<Vec<u8>>>,
) -> Result<(Vec<u8>, Option<String>), String> {
    let mut bytes = Vec::new();
    loop {
        match client_hello(&bytes) {
            Hello::ServerName(name) => return Ok((bytes, name)),
            Hello::NotTls => return Err("not a TLS handshake".into()),
            Hello::Incomplete if bytes.len() > MAX_HELLO + 64 => {
                return Err("not a TLS handshake".into())
            }
            Hello::Incomplete => {}
        }
        match tokio::time::timeout(CONNECT_TIMEOUT, from_workspace.recv()).await {
            Ok(Some(Some(data))) => bytes.extend(data),
            _ => return Err("no TLS handshake".into()),
        }
    }
}

async fn connection(
    id: u32,
    target: String,
    mut from_workspace: mpsc::Receiver<Option<Vec<u8>>>,
    context: Context,
) {
    let (host, address) = match decide(&context.policy, &context.local, &target).await {
        Ok(decided) => decided,
        Err(reason) => return context.refuse(id, &target, reason, false).await,
    };
    // The program sends its ClientHello only after the tunnel is "established"; nothing is
    // connected until its server name is checked.
    if context
        .outgoing
        .send(Frame::new(Kind::Opened, id, vec![]))
        .await
        .is_err()
    {
        return;
    }
    let hello = match first_bytes(&mut from_workspace).await {
        Ok((hello, Some(name))) if name == host => hello,
        Ok((_, Some(name))) => {
            let reason = format!("the TLS server name {name} is not {host}");
            return context.refuse(id, &target, reason, true).await;
        }
        Ok((_, None)) => {
            let reason = "the TLS handshake names no server".to_owned();
            return context.refuse(id, &target, reason, true).await;
        }
        Err(reason) => return context.refuse(id, &target, reason, true).await,
    };
    let mut stream = match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            let reason = format!("{address}: {error}");
            return context.refuse(id, &target, reason, true).await;
        }
        Err(_) => {
            let reason = format!("{address} did not answer in time");
            return context.refuse(id, &target, reason, true).await;
        }
    };
    context.usage.connections.fetch_add(1, Ordering::Relaxed);
    if lock(&context.announced).insert(format!("{target} {}", address.ip())) {
        let _ = context.note.send(format!(
            "[fullrepo network] connected to {target} ({})\n",
            address.ip()
        ));
    }
    let (mut remote_read, mut remote_write) = stream.split();
    if !context.spend(hello.len()) || remote_write.write_all(&hello).await.is_err() {
        let _ = context
            .outgoing
            .send(Frame::new(Kind::Close, id, vec![]))
            .await;
        lock(&context.connections).remove(&id);
        return;
    }
    let mut buffer = vec![0u8; MAX_PAYLOAD];
    loop {
        tokio::select! {
            data = from_workspace.recv() => match data {
                Some(Some(bytes)) => {
                    if !context.spend(bytes.len()) || remote_write.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                _ => break,
            },
            read = tokio::time::timeout(IDLE_TIMEOUT, remote_read.read(&mut buffer)) => match read {
                Ok(Ok(size)) if size > 0 => {
                    if !context.spend(size)
                        || context.outgoing.send(Frame::new(Kind::Data, id, buffer[..size].to_vec())).await.is_err()
                    {
                        break;
                    }
                }
                _ => break,
            },
        }
    }
    let _ = context
        .outgoing
        .send(Frame::new(Kind::Close, id, vec![]))
        .await;
    lock(&context.connections).remove(&id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(hosts: &[&str]) -> Policy {
        Policy {
            network: "registries".into(),
            egress_hosts: hosts.iter().map(|host| host.to_string()).collect(),
            ..Policy::default()
        }
    }

    #[test]
    fn patterns_name_hosts() {
        for good in [
            "pypi.org",
            "*.crates.io",
            "files.pythonhosted.org",
            "a-b.example.org",
        ] {
            assert!(valid_pattern(good), "{good}");
        }
        for bad in [
            "",
            "*",
            "*.",
            "localhost",
            "1.2.3.4",
            "a..b",
            "-a.org",
            "a.org/x",
            "*.*.org",
            "a b.org",
            "a.org:443",
        ] {
            assert!(!valid_pattern(bad), "{bad}");
        }
    }

    #[test]
    fn hosts_match_exactly_or_below_a_suffix() {
        let patterns: Vec<String> = ["pypi.org", "*.crates.io"].map(String::from).to_vec();
        for allowed in ["pypi.org", "PyPI.org.", "index.crates.io", "a.b.crates.io"] {
            assert!(host_allowed(&patterns, allowed), "{allowed}");
        }
        for refused in [
            "crates.io",
            "evilpypi.org",
            "pypi.org.evil.com",
            "xcrates.io",
            "files.pythonhosted.org",
            "",
        ] {
            assert!(!host_allowed(&patterns, refused), "{refused}");
        }
    }

    #[test]
    fn only_public_addresses_are_reachable() {
        for address in [
            "151.101.0.223",
            "8.8.8.8",
            "2a04:4e42::223",
            "2606:4700::1111",
        ] {
            assert!(public(address.parse().unwrap()), "{address}");
        }
        for address in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.85.80.67",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "2001:0:a00:1::",
            "ff02::1",
        ] {
            assert!(!public(address.parse().unwrap()), "{address}");
        }
    }

    #[tokio::test]
    async fn decisions_refuse_ports_addresses_unlisted_and_private_hosts() {
        // localhost would not pass the policy check; decide() must refuse it anyway.
        let policy = policy(&["pypi.org", "localhost", "*.invalid"]);
        for (target, reason) in [
            ("pypi.org:80", "only port 443"),
            ("pypi.org:22", "only port 443"),
            ("1.1.1.1:443", "only host names"),
            ("[2606:4700::1111]:443", "only host names"),
            ("example.com:443", "not an allowed host"),
            ("pypi.org", "not host:port"),
            ("nothing.invalid:443", "does not resolve"),
            ("localhost:443", "non-public address"),
        ] {
            let refused = decide(&policy, &HashSet::new(), target).await.unwrap_err();
            assert!(refused.contains(reason), "{target}: {refused}");
        }
    }

    fn resolved(addresses: &[&str]) -> std::io::Result<Vec<SocketAddr>> {
        Ok(addresses
            .iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443))
            .collect())
    }

    #[tokio::test]
    async fn every_resolved_address_is_checked_and_only_a_checked_one_is_used() {
        let policy = policy(&["registry.example.org"]);
        let local: HashSet<IpAddr> = ["151.101.64.10", "93.184.215.14", "127.0.0.1"]
            .iter()
            .map(|ip| ip.parse().unwrap())
            .collect();
        let target = "registry.example.org:443";
        // DNS rebinding: the same name answers public, then private. Each connection resolves
        // once and connects to what it checked.
        let answers = std::sync::Mutex::new(vec![vec!["10.0.0.5"], vec!["151.101.0.223"]]);
        let next = || {
            let answer = answers.lock().unwrap().pop().unwrap();
            move |_: String, _: u16| async move { resolved(&answer) }
        };
        let first = decide_with(&policy, &local, target, next()).await.unwrap();
        assert_eq!(first.1, "151.101.0.223:443".parse().unwrap());
        let second = decide_with(&policy, &local, target, next())
            .await
            .unwrap_err();
        assert!(second.contains("non-public address (10.0.0.5)"), "{second}");
        for (answer, reason) in [
            (
                vec!["151.101.0.223", "127.0.0.1"],
                "non-public address (127.0.0.1)",
            ),
            (vec!["::ffff:169.254.169.254"], "non-public address"),
            (vec!["::ffff:10.1.1.1"], "non-public address"),
            (vec!["fd00::1"], "non-public address"),
            (vec!["169.254.169.254"], "non-public address"),
            // A public address of the runner host itself, plain or IPv4-mapped.
            (vec!["151.101.64.10"], "address of this runner host"),
            (vec!["::ffff:93.184.215.14"], "address of this runner host"),
            (vec![], "has no address"),
        ] {
            let refused = decide_with(
                &policy,
                &local,
                target,
                |_, _| async move { resolved(&answer) },
            )
            .await
            .unwrap_err();
            assert!(refused.contains(reason), "{refused}");
        }
        for literal in [
            "[::ffff:127.0.0.1]:443",
            "[::1]:443",
            "169.254.169.254:443",
            "203.0.113.7:443",
        ] {
            let refused = decide_with(&policy, &local, literal, |_, _| async {
                resolved(&["8.8.8.8"])
            })
            .await
            .unwrap_err();
            assert!(refused.contains("only host names"), "{literal}: {refused}");
        }
        assert!(!local_addresses().is_empty(), "loopback at least");
    }

    fn real_hello(name: &str) -> Vec<u8> {
        let roots = rustls::RootCertStore::empty();
        let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let mut client = rustls::ClientConnection::new(
            std::sync::Arc::new(config),
            name.to_owned().try_into().unwrap(),
        )
        .unwrap();
        let mut bytes = Vec::new();
        client.write_tls(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn the_server_name_comes_from_a_complete_client_hello() {
        let hello = real_hello("PyPI.org");
        assert_eq!(
            client_hello(&hello),
            Hello::ServerName(Some("pypi.org".into()))
        );
        for cut in [0, 1, 4, 5, 40, hello.len() - 1] {
            assert_eq!(client_hello(&hello[..cut]), Hello::Incomplete, "{cut}");
        }
        // The same handshake split into two records.
        let body = &hello[5..];
        let mut split = Vec::new();
        for part in [&body[..30], &body[30..]] {
            split.extend_from_slice(&[0x16, 0x03, 0x01]);
            split.extend_from_slice(&(part.len() as u16).to_be_bytes());
            split.extend_from_slice(part);
        }
        assert_eq!(
            client_hello(&split),
            Hello::ServerName(Some("pypi.org".into()))
        );
        assert_eq!(
            client_hello(b"GET / HTTP/1.1\r\nHost: pypi.org\r\n\r\n"),
            Hello::NotTls
        );
        assert_eq!(client_hello(b"SSH-2.0-OpenSSH_9.6\r\n"), Hello::NotTls);
        assert_eq!(client_hello(&[0x16, 0x03, 0x01, 0x00, 0x00]), Hello::NotTls);
        let mut server_hello = hello.clone();
        server_hello[5] = 0x02;
        assert_eq!(client_hello(&server_hello), Hello::NotTls);
    }

    #[test]
    fn the_byte_budget_stops_transfer_at_its_limit() {
        let (note, mut notes) = mpsc::unbounded_channel();
        let (outgoing, _queue) = mpsc::channel(1);
        let context = Context {
            outgoing,
            policy: Arc::new(Policy {
                egress_bytes: 100,
                ..policy(&["pypi.org"])
            }),
            local: Arc::default(),
            usage: Arc::default(),
            note,
            connections: Arc::default(),
            announced: Arc::default(),
        };
        assert!(context.spend(60));
        assert!(context.spend(40));
        assert!(!context.spend(1), "the 101st byte is not forwarded");
        assert!(!context.spend(1));
        assert_eq!(
            context.usage.bytes.load(Ordering::Relaxed),
            100,
            "only forwarded bytes count"
        );
        assert!(notes.try_recv().unwrap().contains("used its 100 bytes"));
        assert!(notes.try_recv().is_err(), "announced once");
    }
}
