//! PackCodecTest scenarios, with rejected uploads checked against PostgreSQL and staging.
mod common;

use common::*;
use fullrepo_core::ObjectId;
use fullrepo_remote::pack::{encode_pack, PackError, PackWriter};
use rand::{rngs::StdRng, Rng, RngCore, SeedableRng};
use serde_json::json;

const HELLO: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[test]
fn writer_produces_the_known_fixture() {
    let objects: [&[u8]; 2] = [b"hello\n", b""];
    let compressed = encode_pack(
        Vec::new(),
        2,
        objects
            .into_iter()
            .map(|bytes| (ObjectId::hash_bytes(bytes), bytes.len() as u64, bytes)),
    )
    .unwrap();
    assert_eq!(
        zstd::decode_all(compressed.as_slice()).unwrap(),
        known_pack()
    );
}

#[tokio::test]
async fn reader_accepts_the_known_fixture() {
    run(|http| {
        let repo = http.new_repo();
        assert_eq!(
            upload(&repo, zstd_compress(&known_pack())).ok(),
            json!({"stored":2,"alreadyPresent":0})
        );
        for (hash, bytes) in [(HELLO, b"hello\n".as_slice()), (EMPTY, b"".as_slice())] {
            let fetched = repo.get(&format!("/blobs/{hash}")).send().expect(200);
            assert_eq!(fetched.body, bytes);
        }
    })
    .await;
}

#[tokio::test]
async fn round_trip_of_fifty_objects() {
    run(|http| {
        let repo = http.new_repo();
        let mut rng = StdRng::seed_from_u64(42);
        let objects: Vec<_> = (0..50)
            .map(|_| {
                let mut bytes = vec![0; rng.gen_range(0..200_000)];
                rng.fill_bytes(&mut bytes);
                bytes
            })
            .collect();
        let compressed = encode_pack(
            Vec::new(),
            objects.len() as u32,
            objects.iter().map(|bytes| {
                (
                    ObjectId::hash_bytes(bytes),
                    bytes.len() as u64,
                    bytes.as_slice(),
                )
            }),
        )
        .unwrap();
        assert_eq!(
            upload(&repo, compressed).ok(),
            json!({"stored":50,"alreadyPresent":0})
        );
        let hashes: Vec<_> = objects.iter().map(|bytes| sha256_hex(bytes)).collect();
        let download = repo
            .sync_post("/objects/download", &json!({"hashes":hashes}))
            .send()
            .expect(200);
        let decoded = parse_pack(&zstd::decode_all(download.body.as_slice()).unwrap());
        assert_eq!(decoded, hashes.into_iter().zip(objects).collect::<Vec<_>>());
    })
    .await;
}

async fn rejected_packs(packs: Vec<Vec<u8>>, reason: Option<&str>) {
    let server = Server::start().await;
    let http = Http::new(&server);
    let reason = reason.map(str::to_owned);
    let checks = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        for pack in packs {
            let body = expect_error(upload(&repo, pack), 422, "corrupt_pack");
            if let Some(reason) = &reason {
                assert_eq!(body["reason"], reason.as_str(), "{body}");
            }
        }
    })
    .await;
    let blobs: i64 = sqlx::query_scalar("SELECT count(*) FROM fullrepo_blobs")
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
    let staging = server
        .state
        .config
        .fullrepo
        .storage
        .local
        .base_path
        .join(".staging");
    let leftovers = staging.read_dir().unwrap().count();
    server.close().await;
    checks.unwrap();
    assert_eq!(blobs, 0);
    assert_eq!(leftovers, 0);
}

#[tokio::test]
async fn rejects_bad_hash() {
    let mut raw = known_pack();
    let end_of_hello = raw.len() - 8 - 32 - 1;
    raw[end_of_hello] ^= 1;
    rejected_packs(vec![zstd_compress(&raw)], Some("hash_mismatch")).await;
}

#[tokio::test]
async fn rejects_truncated_content() {
    let raw = known_pack();
    let packs = [raw.len() - 1, 6, 0]
        .into_iter()
        .map(|len| zstd_compress(&raw[..len]))
        .collect();
    rejected_packs(packs, Some("truncated")).await;
}

#[tokio::test]
async fn rejects_truncated_compressed_stream() {
    let mut compressed = zstd_compress(&known_pack());
    compressed.truncate(compressed.len() - 3);
    rejected_packs(vec![compressed], None).await;
}

#[tokio::test]
async fn rejects_trailing_bytes() {
    let mut raw = known_pack();
    raw.push(0);
    rejected_packs(vec![zstd_compress(&raw)], Some("trailing_bytes")).await;
}

#[tokio::test]
async fn rejects_garbage_after_the_frame() {
    let mut compressed = zstd_compress(&known_pack());
    compressed.extend([1, 0, 0, 0]);
    rejected_packs(vec![compressed], None).await;
}

#[tokio::test]
async fn rejects_bad_magic_and_non_zstd() {
    let mut raw = known_pack();
    raw[0] = b'X';
    rejected_packs(vec![zstd_compress(&raw)], Some("bad_magic")).await;
    rejected_packs(vec![b"this is not zstd".to_vec()], Some("bad_compression")).await;
}

#[tokio::test]
async fn rejects_oversized_object_length() {
    let mut raw = pack_of(&[b""]);
    raw[40..48].copy_from_slice(&i64::MAX.to_be_bytes());
    rejected_packs(vec![zstd_compress(&raw)], Some("object_too_large")).await;
}

#[test]
fn writer_refuses_to_finish_an_incomplete_pack() {
    let mut writer = PackWriter::new(Vec::new(), 2).unwrap();
    writer
        .add(&ObjectId::from_hex(HELLO).unwrap(), 6, &mut &b"hello\n"[..])
        .unwrap();
    assert!(matches!(
        writer.finish(),
        Err(PackError::CountMismatch { .. })
    ));
}
