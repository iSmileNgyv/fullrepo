mod common;

use common::*;

#[tokio::test]
async fn web_ui_is_served_with_spa_fallback() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>shell</html>").unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/app.js"), "console.log(1)").unwrap();
    let server = Server::start_web(dir.path().to_owned()).await;
    let http = Http::new(&server);
    let result = tokio::task::spawn_blocking(move || {
        // Static assets are served as-is.
        let asset = http.req("GET", "/assets/app.js").send().expect(200);
        assert_eq!(asset.text(), "console.log(1)");
        // Client-side routes fall back to index.html with status 200.
        for path in [
            "/",
            "/login",
            "/repo/blob/main/src/a.rs",
            "/repo/compare/a...b",
        ] {
            let page = http.req("GET", path).send().expect(200);
            assert_eq!(page.text(), "<html>shell</html>", "{path}");
        }
        // Backend namespaces never fall back.
        for path in ["/api/nope", "/auth/nope", "/healthz/x"] {
            let r = http.req("GET", path).send();
            assert_eq!(r.status, 404, "{path}");
            assert_eq!(r.json()["errorCode"], "NOT_FOUND", "{path}");
        }
        assert_eq!(http.req("GET", "/healthz").send().expect(200).text(), "ok");
        // Only GET/HEAD fall back.
        assert_eq!(http.req("POST", "/somewhere").send().status, 404);
    })
    .await;
    server.close().await;
    if let Err(error) = result {
        std::panic::resume_unwind(error.into_panic());
    }
}

#[tokio::test]
async fn unknown_routes_are_404_without_web_dir() {
    run(|http| {
        let r = http.req("GET", "/login").send();
        assert_eq!(r.status, 404);
        assert_eq!(r.json()["errorCode"], "NOT_FOUND");
    })
    .await;
}
