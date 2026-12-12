//! Network access of one execution under the `registries` policy.
//!
//! The workspace container keeps `--network=none`. For an execution that asks for the network, the
//! runner starts `fullrepo-helper proxy` inside it: an HTTP `CONNECT` proxy on the container's
//! loopback whose connections arrive here as frames over that `docker exec`'s standard streams. The
//! runner decides each one: HTTPS (port 443) to a host of the owner's `egress_hosts`, by name, that
//! resolves to public addresses only, within the execution's byte budget. When the execution ends
//! the bridge ends, and with it every connection.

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

/// Why a connection to `target` is refused, or the public address to connect to.
pub async fn decide(policy: &Policy, target: &str) -> Result<SocketAddr, String> {
    let (host, port) = split_target(target)?;
    if port != PORT {
        return Err(format!("only port {PORT} (HTTPS) is allowed"));
    }
    if !host_allowed(&policy.egress_hosts, &host) {
        return Err(format!(
            "{host} is not an allowed host of this runner's network policy"
        ));
    }
    let addresses: Vec<SocketAddr> = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio::net::lookup_host((host.as_str(), port)),
    )
    .await
    .map_err(|_| format!("{host} did not resolve in time"))?
    .map_err(|error| format!("{host} does not resolve: {error}"))?
    .collect();
    if addresses.is_empty() {
        return Err(format!("{host} has no address"));
    }
    if let Some(private) = addresses.iter().find(|address| !public(address.ip())) {
        return Err(format!(
            "{host} resolves to a non-public address ({})",
            private.ip()
        ));
    }
    Ok(addresses[0])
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
    usage: Arc<Usage>,
    note: mpsc::UnboundedSender<String>,
    connections: Connections,
    announced: Arc<Mutex<HashSet<String>>>,
}

impl Context {
    /// Counts bytes against the budget; false once it is used up.
    fn spend(&self, bytes: usize) -> bool {
        let used = self.usage.bytes.fetch_add(bytes as u64, Ordering::Relaxed) + bytes as u64;
        if used <= self.policy.egress_bytes {
            return true;
        }
        if lock(&self.announced).insert("\0budget".into()) {
            let _ = self.note.send(format!(
                "[fullrepo network] stopped: the execution used its {} bytes of network transfer\n",
                self.policy.egress_bytes
            ));
        }
        false
    }
}

async fn connection(
    id: u32,
    target: String,
    mut from_workspace: mpsc::Receiver<Option<Vec<u8>>>,
    context: Context,
) {
    let opened = match decide(&context.policy, &target).await {
        Ok(address) => tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address))
            .await
            .map_err(|_| format!("{target} did not answer in time"))
            .and_then(|result| result.map_err(|error| format!("{target}: {error}"))),
        Err(reason) => Err(reason),
    };
    let mut stream = match opened {
        Ok(stream) => stream,
        Err(reason) => {
            context.usage.refused.fetch_add(1, Ordering::Relaxed);
            let _ = context
                .note
                .send(format!("[fullrepo network] refused {target}: {reason}\n"));
            let _ = context
                .outgoing
                .send(Frame::new(Kind::Refused, id, reason.into_bytes()))
                .await;
            lock(&context.connections).remove(&id);
            return;
        }
    };
    context.usage.connections.fetch_add(1, Ordering::Relaxed);
    if lock(&context.announced).insert(target.clone()) {
        let _ = context
            .note
            .send(format!("[fullrepo network] connected to {target}\n"));
    }
    if context
        .outgoing
        .send(Frame::new(Kind::Opened, id, vec![]))
        .await
        .is_err()
    {
        return;
    }
    let (mut remote_read, mut remote_write) = stream.split();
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
            let refused = decide(&policy, target).await.unwrap_err();
            assert!(refused.contains(reason), "{target}: {refused}");
        }
    }
}
