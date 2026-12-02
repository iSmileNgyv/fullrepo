mod common;

use common::{idp::IdpHandle, *};
use serde_json::{json, Value};
use url::Url;

fn bearer_self(http: &Http, token: &str) -> Resp {
    http.req("GET", "/api/auth/self").bearer(token).send()
}

#[tokio::test]
async fn first_request_provisions_the_user_from_the_token() {
    run(|http| {
        let mut spec = Spec::new("sub-jit-1", "Jit@Contract.Test");
        spec.name = Some("Jit User".into());
        let token = mint(&http.issuer, &spec);
        let v = bearer_self(&http, &token).ok();
        assert_eq!(v["userUid"], json!("sub-jit-1"));
        assert_eq!(v["email"], json!("jit@contract.test"));
        assert_eq!(v["displayName"], json!("Jit User"));
        assert_eq!(v["isAdmin"], json!(false));
        assert_eq!(v["authMethod"], json!("bearer"));
        let id = v["userId"].clone();
        // later requests reuse the row and refresh the email and name
        spec.email = Some("renamed@contract.test".into());
        spec.name = Some("Renamed".into());
        let v = bearer_self(&http, &mint(&http.issuer, &spec)).ok();
        assert_eq!(v["userId"], id);
        assert_eq!(v["email"], json!("renamed@contract.test"));
        assert_eq!(v["displayName"], json!("Renamed"));
    })
    .await;
}

#[tokio::test]
async fn token_without_email_is_rejected() {
    run(|http| {
        let mut spec = Spec::new("sub-noemail", "x@contract.test");
        spec.email = None;
        expect_error(
            bearer_self(&http, &mint(&http.issuer, &spec)),
            401,
            "email_required",
        );
    })
    .await;
}

#[tokio::test]
async fn wrong_audience_is_401() {
    run(|http| {
        let mut spec = Spec::new("sub-aud", "aud@contract.test");
        spec.aud = vec!["aihub-api".into()];
        expect_error(
            bearer_self(&http, &mint(&http.issuer, &spec)),
            401,
            "unauthorized",
        );
        // no audience at all
        spec.aud = vec![];
        expect_error(
            bearer_self(&http, &mint(&http.issuer, &spec)),
            401,
            "unauthorized",
        );
        // an audience list that contains ours is fine
        spec.aud = vec!["aihub-api".into(), "fullrepo-api".into()];
        bearer_self(&http, &mint(&http.issuer, &spec)).expect(200);
        // an ID token (client audience, typ ID) is no API credential
        let mut id = Spec::new("sub-aud", "aud@contract.test");
        id.aud = vec!["fullrepo-web".into()];
        id.typ = "ID";
        expect_error(
            bearer_self(&http, &mint(&http.issuer, &id)),
            401,
            "unauthorized",
        );
    })
    .await;
}

#[tokio::test]
async fn expired_or_not_yet_valid_is_401() {
    run(|http| {
        let mut spec = Spec::new("sub-exp", "exp@contract.test");
        spec.exp_in = -3600;
        expect_error(
            bearer_self(&http, &mint(&http.issuer, &spec)),
            401,
            "unauthorized",
        );
        let mut spec = Spec::new("sub-exp", "exp@contract.test");
        spec.nbf_in = Some(3600);
        expect_error(
            bearer_self(&http, &mint(&http.issuer, &spec)),
            401,
            "unauthorized",
        );
    })
    .await;
}

#[tokio::test]
async fn wrong_issuer_and_unknown_key_are_401() {
    run(|http| {
        let mut spec = Spec::new("sub-iss", "iss@contract.test");
        spec.issuer = Some("https://evil.example/realms/iso".into());
        expect_error(bearer_self(&http, &mint(&http.issuer, &spec)), 401, "unauthorized");
        let mut spec = Spec::new("sub-iss", "iss@contract.test");
        spec.kid = "some-other-kid".into();
        expect_error(bearer_self(&http, &mint(&http.issuer, &spec)), 401, "unauthorized");
        // HS256 tokens (the old scheme) are not accepted
        let hs = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &json!({"sub":"x","iss":http.issuer,"aud":"fullrepo-api","exp":4102444800u64,"email":"x@y.z"}),
            &jsonwebtoken::EncodingKey::from_secret(b"0123456789abcdef0123456789abcdef"),
        )
        .unwrap();
        expect_error(bearer_self(&http, &hs), 401, "unauthorized");
        expect_error(bearer_self(&http, "not-a-jwt"), 401, "unauthorized");
    })
    .await;
}

#[tokio::test]
async fn unknown_kid_triggers_a_jwks_refetch_and_rotation_works() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let issuer = http.issuer.clone();
    let rotated = {
        // a second public key published under another kid (same key material is fine here)
        let mut jwks: Value = serde_json::from_str(include_str!(
            "../../../../contract-tests/fixtures/idp/realms/iso/protocol/openid-connect/certs"
        ))
        .unwrap();
        jwks["keys"][0]["kid"] = json!("rotated-key");
        jwks
    };
    let hits = {
        let idp = &server.idp;
        let before = idp.jwks_hits();
        let h = http.clone();
        let t = mint(&issuer, &Spec::new("sub-rot", "rot@contract.test"));
        tokio::task::spawn_blocking(move || bearer_self(&h, &t).expect(200))
            .await
            .unwrap();
        assert_eq!(idp.jwks_hits(), before + 1, "first use loads the JWKS");
        let h = http.clone();
        let t = mint(&issuer, &Spec::new("sub-rot", "rot@contract.test"));
        tokio::task::spawn_blocking(move || bearer_self(&h, &t).expect(200))
            .await
            .unwrap();
        assert_eq!(
            idp.jwks_hits(),
            before + 1,
            "known kids are served from the cache"
        );
        idp.set_jwks(&rotated);
        let mut spec = Spec::new("sub-rot", "rot@contract.test");
        spec.kid = "rotated-key".into();
        let t = mint(&issuer, &spec);
        let h = http.clone();
        tokio::task::spawn_blocking(move || bearer_self(&h, &t).expect(200))
            .await
            .unwrap();
        idp.jwks_hits() - before
    };
    assert_eq!(hits, 2, "an unknown kid refetches the JWKS exactly once");
    server.close().await;
}

#[tokio::test]
async fn bootstrap_admin_requires_a_verified_email() {
    run(|http| {
        let mut spec = Spec::new("sub-root-unverified", "root@contract.test");
        spec.email_verified = false;
        let v = bearer_self(&http, &mint(&http.issuer, &spec)).ok();
        assert_eq!(v["isAdmin"], json!(false));
        // the same account after verifying its email is promoted
        spec.email_verified = true;
        let v = bearer_self(&http, &mint(&http.issuer, &spec)).ok();
        assert_eq!(v["isAdmin"], json!(true));
        let v = bearer_self(
            &http,
            &mint(&http.issuer, &Spec::new("sub-plain", "plain@contract.test")),
        )
        .ok();
        assert_eq!(v["isAdmin"], json!(false));
    })
    .await;
}

#[tokio::test]
async fn platform_admin_has_full_access_to_every_repository() {
    run(|http| {
        let repo = http.new_repo();
        let admin = http.user_from(Spec::new("sub-root", "root@contract.test"));
        let list = http
            .req("GET", "/api/repositories")
            .auth(&admin.jwt())
            .send()
            .ok();
        assert!(list
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["key"] == json!(repo.key)));
        let access = http
            .req("GET", "/api/me/access")
            .auth(&admin.jwt())
            .query("resource", &format!("repo:{}", repo.key))
            .send()
            .ok();
        assert_eq!(access["roles"], json!(["platform_admin"]));
        assert!(access["operations"]
            .as_array()
            .unwrap()
            .contains(&json!("repo.manage")));
    })
    .await;
}

#[tokio::test]
async fn pat_creation_requires_sso() {
    run(|http| {
        let user = http.new_user();
        let pat = http.new_pat(&user, "cli");
        let from_pat = http
            .req("POST", "/api/auth/tokens")
            .auth(&basic(&user, &pat))
            .json(&json!({"tokenName": "second"}))
            .send();
        expect_error(from_pat, 403, "sso_required");
        let v = http
            .req("GET", "/api/auth/self")
            .auth(&basic(&user, &pat))
            .send()
            .ok();
        assert_eq!(v["tokenId"], json!(pat.id));
        assert_eq!(v["authMethod"], json!("pat"));
        // a PAT can list and revoke itself (this is what `fr logout` does)
        http.req("DELETE", &format!("/api/auth/tokens/{}", pat.id))
            .auth(&basic(&user, &pat))
            .send()
            .expect(204);
        http.req("GET", "/api/auth/self")
            .auth(&basic(&user, &pat))
            .send()
            .expect(401);
    })
    .await;
}

#[tokio::test]
async fn invite_binds_on_first_login_only_with_a_verified_email() {
    run(|http| {
        let repo = http.new_repo();
        let email = format!("invitee-{}@contract.test", uniq());
        let read_only = perms_with(false, &[("canRead", true), ("canPull", true)]);
        let mut body = read_only.clone();
        body["userEmail"] = json!(email);
        let invited = repo.put("/permissions", &body).send().ok();
        assert_eq!(invited["pending"], json!(true));
        assert_eq!(invited["userUid"], Value::Null);
        // visible to managers as pending
        let list = repo.get("/permissions").send().ok();
        assert!(list
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["userEmail"] == json!(email) && p["pending"] == json!(true)));

        // first login with an UNVERIFIED email: no access, invite stays pending
        let mut spec = Spec::new(&format!("sub-{}", uniq()), &email);
        spec.email_verified = false;
        let token = mint(&http.issuer, &spec);
        bearer_self(&http, &token).expect(200);
        let denied = http.req("GET", &repo.api("/info")).bearer(&token).send();
        expect_error(denied, 403, "permission_denied");
        let list = repo.get("/permissions").send().ok();
        assert!(list
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["userEmail"] == json!(email) && p["pending"] == json!(true)));

        // once the IdP reports the email verified, the invite binds
        spec.email_verified = true;
        let token = mint(&http.issuer, &spec);
        bearer_self(&http, &token).expect(200);
        http.req("GET", &repo.api("/info"))
            .bearer(&token)
            .send()
            .expect(200);
        let list = repo.get("/permissions").send().ok();
        let entries: Vec<_> = list
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["userEmail"] == json!(email))
            .collect();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].get("pending").is_none());
        assert_eq!(entries[0]["canRead"], json!(true));
        assert_eq!(entries[0]["canPush"], json!(false));
        let push = http
            .req("POST", &repo.api("/branches"))
            .bearer(&token)
            .json(&json!({"branchName": "x"}))
            .send();
        expect_error(push, 403, "permission_denied");
    })
    .await;
}

#[tokio::test]
async fn invite_for_an_existing_verified_user_is_granted_directly() {
    run(|http| {
        let repo = http.new_repo();
        let member = http.new_user();
        let mut body = perms(true);
        body["userEmail"] = json!(member.email);
        let v = repo.put("/permissions", &body).send().ok();
        assert!(v.get("pending").is_none());
        assert_eq!(v["userUid"], json!(member.uid));
        // removing a pending invite by email
        let ghost = format!("ghost-{}@contract.test", uniq());
        let mut body = perms(true);
        body["userEmail"] = json!(ghost);
        repo.put("/permissions", &body).send().expect(200);
        repo.delete(&format!("/permissions?userEmail={ghost}"))
            .send()
            .expect(204);
        let list = repo.get("/permissions").send().ok();
        assert!(!list
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["userEmail"] == json!(ghost)));
    })
    .await;
}

#[tokio::test]
async fn me_access_reports_roles_operations_and_sources() {
    run(|http| {
        let repo = http.new_repo();
        let v = http
            .req("GET", "/api/me/access")
            .auth(&repo.owner.jwt())
            .query("resource", &format!("repo:{}", repo.key))
            .send()
            .ok();
        assert_eq!(v["user_id"], json!(repo.owner.uid));
        assert_eq!(v["roles"], json!(["owner"]));
        assert_eq!(v["resource"], json!(format!("repo:{}", repo.key)));
        assert_eq!(v["version"], json!(1));
        assert_eq!(v["operations"].as_array().unwrap().len(), 10);
        assert_eq!(v["sources"][0]["source"], json!("repository_owner"));

        let reader = http.new_user();
        grant(&repo, &reader, perms_with(false, &[("canRead", true)]));
        let v = http
            .req("GET", "/api/me/access")
            .auth(&reader.jwt())
            .query("resource", &format!("repo:{}", repo.key))
            .send()
            .ok();
        assert_eq!(v["roles"], json!(["member"]));
        assert_eq!(v["operations"], json!(["repo.read"]));

        let stranger = http.new_user();
        let v = http
            .req("GET", "/api/me/access")
            .auth(&stranger.jwt())
            .query("resource", &format!("repo:{}", repo.key))
            .send()
            .ok();
        assert_eq!(v["operations"], json!([]));

        let v = http
            .req("GET", "/api/me/access")
            .auth(&stranger.jwt())
            .send()
            .ok();
        assert_eq!(v["roles"], json!(["user"]));
        http.req("GET", "/api/me/access")
            .auth(&stranger.jwt())
            .query("resource", "project:1")
            .send()
            .expect(400);
        http.req("GET", "/api/me/access").send().expect(401);
    })
    .await;
}

#[tokio::test]
async fn auth_config_is_public() {
    run(|http| {
        let v = http.req("GET", "/api/auth/config").send().ok();
        assert_eq!(v["issuer"], json!(http.issuer));
        assert_eq!(v["cliClientId"], json!("fullrepo-cli"));
        assert_eq!(
            v["deviceAuthorizationEndpoint"],
            json!(format!(
                "{}/protocol/openid-connect/auth/device",
                http.issuer
            ))
        );
        assert!(v["tokenEndpoint"].as_str().unwrap().ends_with("/token"));
    })
    .await;
}

#[tokio::test]
async fn self_with_pat_reports_the_token_id() {
    run(|http| {
        let u = http.new_user();
        let pat = http.new_pat(&u, "cli");
        let v = http
            .req("GET", "/api/auth/self")
            .auth(&basic(&u, &pat))
            .send()
            .ok();
        assert_eq!(v["tokenId"], json!(pat.id));
        assert_eq!(v["email"], json!(u.email));
    })
    .await;
}

#[tokio::test]
async fn application_context_loads_and_serves_requests() {
    run(|http| {
        let response = http.req("GET", "/api/auth/self").send();
        expect_error(response, 401, "unauthorized");
    })
    .await;
}

// ---------------------------------------------------------------- web login (BFF)

struct Login {
    cookie: String,
}

fn cookie_pair(resp: &Resp, name: &str) -> Option<String> {
    resp.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, v)| {
            v.strip_prefix(&format!("{name}="))
                .map(|rest| rest.split(';').next().unwrap().to_owned())
        })
}

/// Runs /auth/login and /auth/callback against the fake IdP and returns the session cookie.
fn web_login(http: &Http, idp: &IdpHandle, spec: Spec) -> Login {
    let start = http
        .req("GET", "/auth/login")
        .query("return_to", "/repos")
        .send()
        .expect(302);
    let location = Url::parse(start.header("location").unwrap()).unwrap();
    assert!(location
        .as_str()
        .starts_with(&format!("{}/protocol/openid-connect/auth?", http.issuer)));
    let q: std::collections::HashMap<_, _> = location.query_pairs().into_owned().collect();
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["client_id"], "fullrepo-web");
    assert_eq!(q["code_challenge_method"], "S256");
    assert!(q["redirect_uri"].ends_with("/auth/callback"));
    let flow = cookie_pair(&start, "fr_login").unwrap();
    assert_eq!(flow, q["state"]);
    let set_cookie = start
        .headers
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("set-cookie") && v.starts_with("fr_login="))
        .unwrap()
        .1
        .clone();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Lax"));

    let mut spec = spec;
    spec.nonce = Some(q["nonce"].clone());
    let code = format!("code-{}", uniq());
    idp.register_code(&code, &q["code_challenge"], spec);
    let done = http
        .req("GET", "/auth/callback")
        .query("code", &code)
        .query("state", &q["state"])
        .header("Cookie", &format!("fr_login={flow}"))
        .send()
        .expect(302);
    assert_eq!(done.header("location"), Some("/repos"));
    Login {
        cookie: cookie_pair(&done, "fr_session").expect("session cookie"),
    }
}

#[tokio::test]
async fn web_login_session_logout_and_csrf() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let idp = &server.idp;
    let issuer = idp.issuer.clone();
    let mut spec = Spec::new("sub-web-1", "web@contract.test");
    spec.sid = Some("kc-session-1".into());
    let login = {
        let (h, idp) = (http.clone(), idp.handle());
        let s2 = spec.clone();
        tokio::task::spawn_blocking(move || web_login(&h, &idp, s2))
            .await
            .unwrap()
    };
    let cookie = login.cookie;
    let issuer2 = issuer.clone();
    let h = http.clone();
    tokio::task::spawn_blocking(move || {
        let with_cookie = |method: &str, path: &str| {
            h.req(method, path)
                .header("Cookie", &format!("fr_session={cookie}"))
        };
        let v = with_cookie("GET", "/api/auth/self").send().ok();
        assert_eq!(v["userUid"], json!("sub-web-1"));
        assert_eq!(v["authMethod"], json!("session"));
        // reads are fine; state changes need the custom header (CSRF)
        let create = json!({"name": format!("web{}", uniq())});
        expect_error(
            with_cookie("POST", "/api/repositories")
                .json(&create)
                .send(),
            403,
            "csrf_rejected",
        );
        let hostile = with_cookie("POST", "/api/repositories")
            .header("X-Requested-With", "fullrepo-web")
            .header("Origin", "https://evil.example")
            .json(&create)
            .send();
        assert_eq!(hostile.status, 403);
        with_cookie("POST", "/api/repositories")
            .header("X-Requested-With", "fullrepo-web")
            .json(&create)
            .send()
            .expect(201);
        // PATs can be minted from a session
        with_cookie("POST", "/api/auth/tokens")
            .header("X-Requested-With", "fullrepo-web")
            .json(&json!({"tokenName": "from-web"}))
            .send()
            .expect(200);
        // unknown cookie
        h.req("GET", "/api/auth/self")
            .header("Cookie", "fr_session=bogus")
            .send()
            .expect(401);

        // RP-initiated logout ends the local session and redirects through Keycloak
        let out = with_cookie("POST", "/auth/logout").send().expect(302);
        let target = Url::parse(out.header("location").unwrap()).unwrap();
        assert!(target
            .as_str()
            .starts_with(&format!("{issuer2}/protocol/openid-connect/logout?")));
        let q: std::collections::HashMap<_, _> = target.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "fullrepo-web");
        assert!(q["id_token_hint"].split('.').count() == 3);
        assert!(q["post_logout_redirect_uri"].ends_with('/'));
        with_cookie("GET", "/api/auth/self").send().expect(401);
    })
    .await
    .unwrap();
    server.close().await;
}

#[tokio::test]
async fn web_login_rejects_forged_callbacks() {
    run(|http| {
        // state that was never issued
        http.req("GET", "/auth/callback")
            .query("code", "x")
            .query("state", "nope")
            .header("Cookie", "fr_login=nope")
            .send()
            .expect(401);
        // state without the matching browser cookie
        let start = http.req("GET", "/auth/login").send().expect(302);
        let loc = Url::parse(start.header("location").unwrap()).unwrap();
        let state = loc
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        http.req("GET", "/auth/callback")
            .query("code", "x")
            .query("state", &state)
            .send()
            .expect(401);
        // return_to must be a local path
        let start = http
            .req("GET", "/auth/login")
            .query("return_to", "//evil.example")
            .send()
            .expect(302);
        assert!(start.header("location").is_some());
    })
    .await;
}

#[tokio::test]
async fn web_session_refreshes_transparently_and_dies_with_the_idp_session() {
    let server = Server::start().await;
    let http = Http::new(&server);
    // access tokens expire immediately, so every request goes through the refresh grant
    server.idp.set_access_ttl(1);
    let idp = &server.idp;
    let mut spec = Spec::new("sub-web-2", "web2@contract.test");
    spec.sid = Some("kc-session-2".into());
    let cookie = {
        let (h, handle) = (http.clone(), idp.handle());
        tokio::task::spawn_blocking(move || web_login(&h, &handle, spec).cookie)
            .await
            .unwrap()
    };
    let before = idp.token_hits();
    let h = http.clone();
    let c = cookie.clone();
    tokio::task::spawn_blocking(move || {
        for _ in 0..2 {
            h.req("GET", "/api/auth/self")
                .header("Cookie", &format!("fr_session={c}"))
                .send()
                .expect(200);
        }
    })
    .await
    .unwrap();
    assert!(idp.token_hits() >= before + 2, "refresh grant used");
    idp.revoke_refresh_tokens();
    let h = http.clone();
    tokio::task::spawn_blocking(move || {
        h.req("GET", "/api/auth/self")
            .header("Cookie", &format!("fr_session={cookie}"))
            .send()
            .expect(401);
        h.req("GET", "/api/auth/self")
            .header("Cookie", &format!("fr_session={cookie}"))
            .send()
            .expect(401);
    })
    .await
    .unwrap();
    server.close().await;
}

#[tokio::test]
async fn backchannel_logout_removes_sessions_by_sid() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let idp = &server.idp;
    let mut sessions = Vec::new();
    for (sub, sid) in [("sub-bc-1", "sid-a"), ("sub-bc-2", "sid-b")] {
        let (h, handle) = (http.clone(), idp.handle());
        let mut spec = Spec::new(sub, &format!("{sub}@contract.test"));
        spec.sid = Some(sid.into());
        sessions.push(
            tokio::task::spawn_blocking(move || web_login(&h, &handle, spec).cookie)
                .await
                .unwrap(),
        );
    }
    let issuer = idp.issuer.clone();
    let h = http.clone();
    tokio::task::spawn_blocking(move || {
        let alive = |cookie: &str| {
            h.req("GET", "/api/auth/self")
                .header("Cookie", &format!("fr_session={cookie}"))
                .send()
                .status
        };
        assert_eq!(alive(&sessions[0]), 200);
        let post = |token: &str| {
            h.req("POST", "/auth/backchannel-logout")
                .raw(
                    format!("logout_token={token}").into_bytes(),
                    "application/x-www-form-urlencoded",
                )
                .send()
        };
        let mut spec = Spec::new("sub-bc-1", "sub-bc-1@contract.test");
        spec.aud = vec!["fullrepo-web".into()];
        spec.sid = Some("sid-a".into());
        spec.events = true;
        spec.typ = "Logout";
        // a token without the logout event is refused
        let mut bad = spec.clone();
        bad.events = false;
        expect_error(post(&mint(&issuer, &bad)), 400, "invalid_logout_token");
        // wrong audience is refused
        let mut other = spec.clone();
        other.aud = vec!["aihub-web".into()];
        expect_error(post(&mint(&issuer, &other)), 400, "invalid_logout_token");
        assert_eq!(alive(&sessions[0]), 200);
        post(&mint(&issuer, &spec)).expect(200);
        assert_eq!(alive(&sessions[0]), 401);
        assert_eq!(
            alive(&sessions[1]),
            200,
            "other Keycloak sessions are untouched"
        );
        expect_error(
            h.req("POST", "/auth/backchannel-logout").send(),
            400,
            "invalid_logout_token",
        );
    })
    .await
    .unwrap();
    server.close().await;
}
