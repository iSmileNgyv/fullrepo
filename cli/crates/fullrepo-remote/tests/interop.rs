//! Pack interop with the server, and transport truncation.

mod support;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;

use fullrepo_remote::flows::download_blobs;
use fullrepo_remote::pack::{decode_pack, encode_pack, CONTENT_TYPE};
use fullrepo_remote::{ObjectId, RemoteClient, RemoteError};
use support::*;

/// The known pack from DESIGN §6.1: objects "hello\n" and "" (empty), uncompressed body.
const KNOWN_BODY_HEX: &str = concat!(
    "43565031",                                                         // "CVP1"
    "00000002",                                                         // count = 2
    "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03", // sha256("hello\n")
    "0000000000000006",                                                 // len = 6
    "68656c6c6f0a",                                                     // "hello\n"
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", // sha256("")
    "0000000000000000",                                                 // len = 0
);

fn unhex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn decode_objects(compressed: &[u8]) -> Vec<(ObjectId, Vec<u8>)> {
    let mut out = Vec::new();
    decode_pack(compressed, |id, _, r| {
        let mut v = Vec::new();
        r.read_to_end(&mut v)?;
        out.push((id, v));
        Ok(())
    })
    .unwrap();
    out
}

#[test]
fn rust_encoder_produces_the_known_pack() {
    let objs = [b"hello\n".to_vec(), Vec::new()];
    let packed = encode_pack(
        Vec::new(),
        2,
        objs.iter()
            .map(|o| (ObjectId::hash_bytes(o), o.len() as u64, &o[..])),
    )
    .unwrap();
    assert_eq!(
        zstd::decode_all(&packed[..]).unwrap(),
        unhex(KNOWN_BODY_HEX)
    );
    let compressed = zstd::encode_all(&unhex(KNOWN_BODY_HEX)[..], 3).unwrap();
    let got = decode_objects(&compressed);
    assert_eq!(
        got[0],
        (ObjectId::hash_bytes(b"hello\n"), b"hello\n".to_vec())
    );
    assert_eq!(got[1], (ObjectId::hash_bytes(b""), Vec::new()));
}

/// Decodes the server-side fixture if the server project has produced it
/// (`server/src/test/resources/v2/known.pack.hex`, uncompressed body as hex).
#[test]
fn server_known_pack_fixture_decodes() {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../server/src/test/resources/v2/known.pack.hex");
    let Ok(text) = std::fs::read_to_string(&p) else {
        eprintln!("skipping: {} not present", p.display());
        return;
    };
    let body = unhex(&text);
    assert_eq!(
        body,
        unhex(KNOWN_BODY_HEX),
        "server fixture differs from §6.1 known pack"
    );
    let compressed = zstd::encode_all(&body[..], 3).unwrap();
    let got = decode_objects(&compressed);
    assert_eq!(got.len(), 2);
}

/// A server that promises a Content-Length, sends half the pack and closes the socket.
#[test]
fn connection_closed_mid_pack_is_an_error_and_stores_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let objs: Vec<Vec<u8>> = (0..50)
        .map(|i| format!("object number {i}").repeat(200).into_bytes())
        .collect();
    let ids: Vec<ObjectId> = objs.iter().map(|o| ObjectId::hash_bytes(o)).collect();
    let packed = encode_pack(
        Vec::new(),
        objs.len() as u32,
        objs.iter()
            .map(|o| (ObjectId::hash_bytes(o), o.len() as u64, &o[..])),
    )
    .unwrap();
    let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let served2 = served.clone();
    // Detached: never joined, so a client that gives up early cannot hang the test.
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut s = stream.unwrap();
            let mut buf = [0u8; 65536];
            let mut req = Vec::new();
            // Read headers + small JSON body.
            loop {
                let n = s.read(&mut buf).unwrap();
                req.extend_from_slice(&buf[..n]);
                if let Some(i) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&req[..i]).to_lowercase();
                    let cl: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map(|v| v.trim().parse().unwrap())
                        .unwrap_or(0);
                    if req.len() >= i + 4 + cl {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n",
                packed.len()
            );
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&packed[..packed.len() / 2]);
            drop(s); // hard close
            served2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let client = RemoteClient::new(&format!("http://{addr}"), REPO, None, test_config()).unwrap();
    let local = FakeLocal::default();
    let err = download_blobs(&client, &local, &ids, None).unwrap_err();
    assert!(
        matches!(err, RemoteError::Pack(_) | RemoteError::Network(_)),
        "{err:?}"
    );
    assert_eq!(
        served.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "1 attempt + 3 retries"
    );
    // Objects fully received before the cut may be stored (they are verified); no object
    // beyond the cut and no partial object can be.
    let st = local.state.lock().unwrap();
    for (id, data) in &st.blobs {
        assert_eq!(ObjectId::hash_bytes(data), *id);
    }
    assert!(st.blobs.len() < objs.len());
}
