use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::head;
use axum::{Json, Router};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

struct Relay {
    url: String,
    task: JoinHandle<()>,
}

impl Relay {
    async fn start(router: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/activity", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { url, task }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn authenticated(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .is_some_and(|v| v == "Bearer fixture-only")
}

#[tokio::test]
async fn relay_routes_an_explicit_profile_and_carries_a_discord_activity() {
    let (tx, mut rx) = mpsc::channel(2);
    let clear = tx.clone();
    let router = Router::new().route("/activity",
        head(|h: HeaderMap| async move {
            if authenticated(&h) { StatusCode::OK } else { StatusCode::UNAUTHORIZED }
        })
        .put(move |h: HeaderMap, Json(value): Json<Value>| async move {
            assert!(authenticated(&h));
            tx.send(value).await.unwrap();
            StatusCode::NO_CONTENT
        })
        .delete(move |h: HeaderMap, Query(params): Query<std::collections::HashMap<String, String>>| async move {
            assert!(authenticated(&h));
            clear.send(json!(params)).await.unwrap();
            StatusCode::NO_CONTENT
        })
    );
    let relay = Relay::start(router).await;
    let mut secret = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut secret, b"fixture-only\n").unwrap();
    let path = secret.path().display().to_string();
    let cfg = config().with_relay_url(&relay.url);

    assert!(cfg.clone().with_relay_bearer_token_file(&path).is_err());
    let app = App::start(
        cfg.with_relay_bearer_token_file(&format!("file://{path}"))
            .unwrap(),
    )
    .await;
    let health = app.health(200).await;
    assert_eq!(health["state"], "degraded");
    assert!(!health.to_string().contains(&relay.url));
    assert!(!health.to_string().contains(PROFILE));
    assert!(!health.to_string().contains("fixture-only"));
    app.rpc("UpdatePresence", update(), 200).await;
    let request = rx.recv().await.unwrap();
    assert_eq!(request["profile_id"], PROFILE);
    let activity = &request["activity"];
    assert_eq!(activity["application_id"], APP);
    assert_eq!(activity["type"], 3);
    assert!(activity.get("activity_type").is_none());
    assert!(activity.get("profile_id").is_none());
    assert!(!activity.to_string().contains("internal-"));

    app.rpc("ClearPresence", json!({"profileId":PROFILE}), 200)
        .await;
    assert_eq!(rx.recv().await.unwrap(), json!({"profile_id":PROFILE}));
}

#[tokio::test]
async fn relay_refuses_redirects_false_health_and_remote_errors() {
    let router = Router::new()
        .route(
            "/activity",
            head(|| async { StatusCode::NOT_FOUND })
                .put(|| async { (StatusCode::TEMPORARY_REDIRECT, [("location", "/elsewhere")]) })
                .delete(|| async { (StatusCode::UNAUTHORIZED, "upstream diagnostic") }),
        )
        .route(
            "/elsewhere",
            axum::routing::put(|| async { StatusCode::OK }),
        );
    let relay = Relay::start(router).await;
    let app = App::start(config().with_relay_url(&relay.url)).await;
    assert_eq!(app.health(503).await["state"], "unhealthy");
    app.rpc("UpdatePresence", update(), 503).await;
    let rejection = app
        .rpc("ClearPresence", json!({"profileId":PROFILE}), 401)
        .await;
    assert!(!rejection.to_string().contains("upstream diagnostic"));
}

#[tokio::test]
async fn relay_observes_retry_after_without_hammering_the_endpoint() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let router = Router::new().route(
        "/activity",
        head(|| async { StatusCode::OK }).put(move || {
            count.fetch_add(1, Ordering::Relaxed);
            async { (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "120")]) }
        }),
    );
    let relay = Relay::start(router).await;
    let app = App::start(config().with_relay_url(&relay.url)).await;
    for _ in 0..2 {
        let error = app.rpc("UpdatePresence", update(), 429).await;
        assert_eq!(error["code"], "resource_exhausted");
    }
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(app.health(503).await["state"], "unhealthy");
    let limits = app.rpc("GetRateLimitStatus", json!({}), 200).await;
    assert!(limits["buckets"][0]["resetAt"].is_string());
}
