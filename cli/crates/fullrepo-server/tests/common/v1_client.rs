#![allow(dead_code)]

use super::server::Server;
use fullrepo_core::ObjectId;
use fullrepo_remote::pack::encode_pack;
use serde_json::{json, Value};
use std::path::PathBuf;

pub fn request(
    base: String,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = ureq::request(method, &format!("{base}{path}"));
    if let Some(auth) = auth {
        request = request.set("Authorization", auth);
    }
    let response = match body {
        Some(body) => request.send_json(body),
        None => request.call(),
    };
    match response {
        Ok(response) if response.status() == 204 => (204, Value::Null),
        Ok(response) | Err(ureq::Error::Status(_, response)) => {
            (response.status(), response.into_json().unwrap())
        }
        Err(error) => panic!("{method} {path}: {error}"),
    }
}

#[derive(Clone)]
pub struct Client {
    base: String,
    auth: String,
    key: String,
    pub id: i64,
}

impl Client {
    pub async fn setup(server: &Server, key: &str) -> Self {
        let base = server.base();
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || {
            let (status, account) = request(
                base.clone(),
                "POST",
                "/api/auth/register",
                None,
                Some(json!({"email":format!("{key}@example.org"),"password":"test-password"})),
            );
            assert_eq!(status, 200, "{account}");
            let auth = format!("Bearer {}", account["accessToken"].as_str().unwrap());
            let (status, repo) = request(
                base.clone(),
                "POST",
                "/api/repositories",
                Some(&auth),
                Some(json!({"name":key,"versioningMode":"project"})),
            );
            assert_eq!(status, 201, "{repo}");
            Self {
                base,
                auth,
                key,
                id: repo["id"].as_i64().unwrap(),
            }
        })
        .await
        .unwrap()
    }

    pub fn path(&self, v2: bool, suffix: &str) -> String {
        let version = if v2 { "/v2" } else { "" };
        format!("/api{version}/repositories/{}{suffix}", self.key)
    }

    pub async fn send(
        &self,
        v2: bool,
        method: &'static str,
        suffix: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let path = self.path(v2, suffix);
        let base = self.base.clone();
        let auth = self.auth.clone();
        tokio::task::spawn_blocking(move || request(base, method, &path, Some(&auth), body))
            .await
            .unwrap()
    }

    pub async fn upload(&self, data: &[Vec<u8>]) -> (u16, Value) {
        let count = data.len() as u32;
        let pack = encode_pack(
            Vec::new(),
            count,
            data.iter().map(|value| {
                (
                    ObjectId::hash_bytes(value),
                    value.len() as u64,
                    value.as_slice(),
                )
            }),
        )
        .unwrap();
        self.raw_pack(pack).await
    }

    pub async fn raw_pack(&self, bytes: Vec<u8>) -> (u16, Value) {
        let url = format!("{}{}", self.base, self.path(true, "/objects/upload"));
        let auth = self.auth.clone();
        tokio::task::spawn_blocking(move || {
            let response = ureq::post(&url)
                .set("Authorization", &auth)
                .set("Content-Type", "application/x-fullrepo-pack")
                .send_bytes(&bytes);
            let response = match response {
                Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                Err(error) => panic!("{error}"),
            };
            (response.status(), response.into_json().unwrap())
        })
        .await
        .unwrap()
    }

    pub fn path_on_disk(&self, server: &Server, content: &[u8]) -> PathBuf {
        let hex = ObjectId::hash_bytes(content).to_hex();
        server
            .state
            .config
            .fullrepo
            .storage
            .local
            .base_path
            .join(&self.key)
            .join(&hex[..2])
            .join(&hex[2..])
    }

    pub async fn push(
        &self,
        branch: &str,
        expected: Option<&str>,
        id: &str,
        commits: Vec<Value>,
    ) -> (u16, Value) {
        self.send(
            true,
            "POST",
            "/push",
            Some(json!({"branch":branch,"expectedHead":expected,"newHead":id,"commits":commits})),
        )
        .await
    }
}
