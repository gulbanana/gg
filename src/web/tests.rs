use std::time::Duration;

use super::create_app;
use crate::RunOptions;
use anyhow::Result;
use axum::{Router, body::Body, http};
use http_body_util::BodyExt;
use serde_json::json;
use tokio::sync::oneshot;
use tower::ServiceExt;

const POLICY: &str = "frame-ancestors 'none'";

fn create_test_app() -> Result<(Router, oneshot::Receiver<()>)> {
    create_test_app_with_policy(POLICY)
}

fn create_test_app_with_policy(
    content_security_policy: &str,
) -> Result<(Router, oneshot::Receiver<()>)> {
    create_app(
        RunOptions {
            context: tauri::generate_context!(),
            workspace: None,
            debug: false,
            is_child: false,
            ignore_immutable: false,
        },
        Duration::from_secs(600),
        vec!["gg.example".to_owned()],
        content_security_policy,
    )
}

/// one per way of serving a request, none of which need a loaded workspace
fn requests() -> Vec<(&'static str, &'static str, serde_json::Value)> {
    vec![
        ("GET", "/", json!(null)),
        ("GET", "/log?revset=@", json!(null)),
        ("GET", "/revision?revset=@", json!(null)),
        ("GET", "/assets/missing.js", json!(null)),
        ("GET", "/missing", json!(null)),
        ("GET", "/api/events", json!(null)),
        ("POST", "/api/query/query_recent_workspaces", json!({})),
        ("POST", "/api/trigger/heartbeat", json!({ "client_id": "" })),
        ("POST", "/api/mutate/undo_everything", json!({})),
    ]
}

async fn send(
    app: &Router,
    (method, uri, body): (&str, &str, serde_json::Value),
    host: &str,
    origin: Option<&str>,
    content_type: &str,
) -> Result<http::StatusCode> {
    let response = send_for_response(app, (method, uri, body), host, origin, content_type).await?;
    Ok(response.status())
}

async fn send_for_response(
    app: &Router,
    (method, uri, body): (&str, &str, serde_json::Value),
    host: &str,
    origin: Option<&str>,
    content_type: &str,
) -> Result<http::Response<Body>> {
    let mut request = http::Request::builder()
        .method(method)
        .uri(uri)
        .header(http::header::HOST, host)
        .header(http::header::CONTENT_TYPE, content_type);
    if let Some(origin) = origin {
        request = request.header(http::header::ORIGIN, origin);
    }
    let request = request.body(Body::from(body.to_string()))?;
    // the body isn't read, because an event stream never ends
    Ok(app.clone().oneshot(request).await?)
}

#[tokio::test]
#[cfg_attr(not(feature = "custom-protocol"), ignore)]
async fn integration_test() -> Result<()> {
    let (app, _shutdown_rx) = create_test_app()?;

    let request = http::Request::builder()
        .uri("/")
        .header(http::header::HOST, "127.0.0.1:8080")
        .body(Body::empty())
        .unwrap();

    let response = app.oneshot(request).await?;
    assert_eq!(response.status(), 200);

    let body_bytes = response.into_body().collect().await?.to_bytes().to_vec();
    let body_str = String::from_utf8(body_bytes)?;
    assert_eq!(&body_str[..15], "<!doctype html>");

    Ok(())
}

// a DNS rebinding page is same-origin with us, but only under its own hostname
#[tokio::test]
async fn rebound_host_is_forbidden() -> Result<()> {
    let (app, _shutdown_rx) = create_test_app()?;
    let workspace = tempfile::tempdir()?;

    let mut requests = requests();
    requests.push((
        "POST",
        "/api/query/query_workspace",
        json!({ "path": workspace.path() }),
    ));
    requests.push(("POST", "/api/mutate/undo_operation", json!({})));

    let json = "application/json";
    for request in requests {
        let uri = request.1;
        for origin in [None, Some("http://attacker.example:8080")] {
            let status = send(&app, request.clone(), "attacker.example:8080", origin, json).await?;
            assert_eq!(status, 403, "{uri} {origin:?}");
        }
    }

    Ok(())
}

// these have no json body, so without an origin check they need no preflight
#[tokio::test]
async fn cross_site_simple_post_is_forbidden() -> Result<()> {
    let (app, _shutdown_rx) = create_test_app()?;

    for uri in [
        "/api/query/query_snapshot",
        "/api/query/query_log_next_page",
        "/api/query/query_recent_workspaces",
    ] {
        for origin in ["https://attacker.example", "http://127.0.0.1:3000", "null"] {
            let request = ("POST", uri, json!({}));
            let status = send(&app, request, "127.0.0.1:8080", Some(origin), "text/plain").await?;
            assert_eq!(status, 403, "{uri} {origin}");
        }
    }

    Ok(())
}

#[tokio::test]
async fn legitimate_sources_are_allowed() -> Result<()> {
    let (app, _shutdown_rx) = create_test_app()?;

    for (host, origin) in [
        ("127.0.0.1:8080", None),
        ("127.0.0.1:8080", Some("http://127.0.0.1:8080")),
        ("localhost:9000", Some("http://localhost:9000")),
        ("gg.example", Some("https://gg.example")),
        ("127.0.0.1:8080", Some("https://gg.example")),
    ] {
        for request in requests() {
            let uri = request.1;
            let status = send(&app, request, host, origin, "application/json").await?;
            // not necessarily a success, but it did reach a handler
            assert_ne!(status, 403, "{uri} {host} {origin:?}");
        }
    }

    Ok(())
}

#[tokio::test]
async fn every_response_has_content_security_policy() -> Result<()> {
    let (app, _shutdown_rx) = create_test_app()?;

    // the last is refused by the same-origin check
    for host in ["127.0.0.1:8080", "attacker.example:8080"] {
        for request in requests() {
            let uri = request.1;
            let response = send_for_response(&app, request, host, None, "application/json").await?;
            let policy = response
                .headers()
                .get(http::header::CONTENT_SECURITY_POLICY);
            assert_eq!(policy.unwrap(), POLICY, "{uri} {host}");
        }
    }

    Ok(())
}

#[tokio::test]
async fn content_security_policy_can_be_overridden() -> Result<()> {
    for (setting, expected) in [
        (
            "frame-ancestors https://gg.example",
            Some("frame-ancestors https://gg.example"),
        ),
        ("", None),
    ] {
        let (app, _shutdown_rx) = create_test_app_with_policy(setting)?;
        let request = ("GET", "/", json!(null));
        let response =
            send_for_response(&app, request, "127.0.0.1:8080", None, "text/plain").await?;
        let policy = response
            .headers()
            .get(http::header::CONTENT_SECURITY_POLICY);
        assert_eq!(policy.map(|p| p.to_str().unwrap()), expected);
    }

    assert!(create_test_app_with_policy("frame-ancestors\n'none'").is_err());

    Ok(())
}
