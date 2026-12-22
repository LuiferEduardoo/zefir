//! Commands run through `zefir_cli::run` against an in-process mock of the
//! Control Plane API: request shapes (paths, queries, bodies, bearer token)
//! and rendered output.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod support;

use clap::Parser as _;
use serde_json::{Value, json};
use support::{Mock, Reply};
use zefir_cli::{Cli, CliError};

const TOKEN: &str = "zft_test_token_abcdefgh";

/// The outcome of one command: its result, stdout and stderr.
struct Run {
    result: Result<(), CliError>,
    out: String,
    err: String,
}

impl Run {
    fn ok(&self) -> &str {
        if let Err(e) = &self.result {
            panic!(
                "command failed: {e}\nstdout: {}\nstderr: {}",
                self.out, self.err
            );
        }
        &self.out
    }

    fn failure(&self) -> String {
        match &self.result {
            Ok(()) => panic!("command succeeded:\n{}", self.out),
            Err(e) => e.to_string(),
        }
    }
}

/// Runs `zefir <args>` against `url` with a throw-away configuration file.
async fn run(url: &str, args: &[&str]) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    run_with_config(url, config.to_str().unwrap(), args).await
}

async fn run_with_config(url: &str, config: &str, args: &[&str]) -> Run {
    let mut command_line = vec!["zefir", "--config", config, "--url", url, "--token", TOKEN];
    command_line.extend_from_slice(args);
    run_argv(&command_line).await
}

async fn run_argv(argv: &[&str]) -> Run {
    let cli = Cli::try_parse_from(argv).unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let result = zefir_cli::run(cli, &mut out, &mut err).await;
    Run {
        result,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn service(id: &str, name: &str, image: &str) -> Value {
    json!({
        "id": id, "project_id": "p1", "name": name, "image": image, "tier": "normal",
        "port": 8080, "env": ["RUST_LOG"], "secrets": ["DATABASE_URL"],
        "probe": { "kind": "http", "path": "/healthz", "port": 8080, "interval_ms": 5000,
                   "timeout_ms": 2000, "healthy_threshold": 3, "unhealthy_threshold": 3 },
        "stop_grace_secs": 20, "migrate_cmd": null, "desired_state": "running",
        "shed": false, "domains": ["api.example.com"],
        "created_at": 1_767_225_600_000_i64, "updated_at": 1_767_225_600_000_i64
    })
}

fn deployment(id: &str, status: &str, finished: bool, error: Option<&str>) -> Value {
    json!({
        "id": id, "service_id": "s1", "release_id": "r1", "status": status,
        "trigger": "manual", "started_at": 1_767_225_600_000_i64,
        "finished_at": if finished { json!(1_767_225_612_000_i64) } else { Value::Null },
        "error": error, "image": "nginx@sha256:abc"
    })
}

fn event(status: &str, message: &str) -> Value {
    json!({ "status": status, "message": message, "at": 1_767_225_601_000_i64 })
}

fn health(id: &str, project: &str, name: &str, state: &str) -> Value {
    json!({
        "service": { "id": id, "project": project, "name": name },
        "state": state, "since": 1_767_225_600_000_i64, "last_checked": 1_767_225_605_000_i64,
        "last_error": null, "consecutive_failures": 0, "restarts": 1, "crash_looping": false
    })
}

#[tokio::test]
async fn ps_lists_services_of_every_project_with_health() {
    let mut worker = service("s2", "worker", "busybox");
    worker["shed"] = json!(true);
    worker["port"] = Value::Null;
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects",
        vec![Reply::json(
            200,
            &json!([{ "id": "p1", "name": "shop", "internal_network": false, "created_at": 0 }]),
        )],
    )
    .on(
        "GET",
        "/projects/shop/services",
        vec![Reply::json(
            200,
            &json!([service("s1", "api", "nginx:1"), worker]),
        )],
    )
    .on(
        "GET",
        "/health",
        vec![Reply::json(
            200,
            &json!([health("s1", "shop", "api", "healthy")]),
        )],
    );
    let url = mock.start().await;

    let run = run(&url, &["ps"]).await;
    let out = run.ok();
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("SERVICE"), "{out}");
    assert!(lines[1].starts_with("shop/api"), "{out}");
    assert!(
        lines[1].contains("running") && lines[1].contains("healthy"),
        "{out}"
    );
    assert!(lines[1].contains("api.example.com"), "{out}");
    assert!(
        lines[2].starts_with("shop/worker") && lines[2].contains("shed"),
        "{out}"
    );

    // Every request carries the token.
    for request in mock.requests() {
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

#[tokio::test]
async fn ps_works_without_an_agent_and_json_adds_the_project() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services",
        vec![Reply::json(200, &json!([service("s1", "api", "nginx:1")]))],
    )
    .on(
        "GET",
        "/health",
        vec![Reply::error(503, "no agent attached")],
    );
    let url = mock.start().await;

    let run1 = run(&url, &["ps", "shop"]).await;
    assert!(run1.ok().contains("shop/api"));
    assert!(mock.requests_to("GET", "/projects").is_empty());

    let run2 = run(&url, &["services", "list", "shop", "--json"]).await;
    let value: Value = serde_json::from_str(run2.ok()).unwrap();
    assert_eq!(value[0]["project"], "shop");
    assert_eq!(value[0]["name"], "api");
}

#[tokio::test]
async fn services_show_prints_configuration_and_health() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api",
        vec![Reply::json(200, &service("s1", "api", "nginx:1"))],
    )
    .on(
        "GET",
        "/projects/shop/services/api/health",
        vec![Reply::json(
            200,
            &json!({ "state": "unknown", "monitored": false }),
        )],
    );
    let url = mock.start().await;

    let run = run(&url, &["services", "show", "shop/api"]).await;
    let out = run.ok();
    assert!(out.contains("Image:"), "{out}");
    assert!(out.contains("nginx:1"), "{out}");
    assert!(out.contains("not monitored"), "{out}");
    assert!(out.contains("http /healthz on port 8080"), "{out}");
    assert!(out.contains("DATABASE_URL"), "{out}");
}

#[tokio::test]
async fn start_stop_and_restart_post_to_the_service() {
    let mock = Mock::new();
    for verb in ["start", "stop", "restart"] {
        mock.on(
            "POST",
            &format!("/projects/shop/services/api/{verb}"),
            vec![Reply::no_content()],
        );
    }
    let url = mock.start().await;

    assert_eq!(
        run(&url, &["start", "shop/api"]).await.ok(),
        "Started shop/api.\n"
    );
    assert_eq!(
        run(&url, &["stop", "shop/api"]).await.ok(),
        "Stopped shop/api.\n"
    );
    assert_eq!(
        run(&url, &["restart", "shop/api"]).await.ok(),
        "Restarted shop/api.\n"
    );
    assert_eq!(mock.requests().len(), 3);
}

#[tokio::test]
async fn deploy_defaults_to_the_configured_image() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api",
        vec![Reply::json(
            200,
            &service("s1", "api", "ghcr.io/acme/api:1.4.0"),
        )],
    )
    .on(
        "POST",
        "/projects/shop/services/api/deployments",
        vec![Reply::json(
            202,
            &json!({ "deployment_id": "d1", "status": "queued", "url": "/api/v1/deployments/d1" }),
        )],
    );
    let url = mock.start().await;

    let run1 = run(&url, &["deploy", "shop/api"]).await;
    assert!(
        run1.ok()
            .contains("Deployment d1 of shop/api (ghcr.io/acme/api:1.4.0) is queued")
    );
    let posted = mock.requests_to("POST", "/projects/shop/services/api/deployments");
    assert_eq!(
        posted[0].json(),
        json!({ "image": "ghcr.io/acme/api:1.4.0" })
    );

    let run2 = run(
        &url,
        &["deploy", "shop/api", "--image", "nginx:2", "--json"],
    )
    .await;
    let value: Value = serde_json::from_str(run2.ok()).unwrap();
    assert_eq!(value["deployment_id"], "d1");
    let posted = mock.requests_to("POST", "/projects/shop/services/api/deployments");
    assert_eq!(posted[1].json(), json!({ "image": "nginx:2" }));
    // The service was only fetched for the first deploy.
    assert_eq!(
        mock.requests_to("GET", "/projects/shop/services/api").len(),
        1
    );
}

fn mock_followed_deploy(mock: &Mock, states: &[Value], events: &[Value]) {
    mock.on(
        "POST",
        "/projects/shop/services/api/deployments",
        vec![Reply::json(
            202,
            &json!({ "deployment_id": "d1", "status": "queued", "url": "/api/v1/deployments/d1" }),
        )],
    )
    .on(
        "GET",
        "/deployments/d1",
        states.iter().map(|s| Reply::json(200, s)).collect(),
    )
    .on(
        "GET",
        "/deployments/d1/events",
        events.iter().map(|e| Reply::json(200, e)).collect(),
    );
}

#[tokio::test]
async fn deploy_follow_prints_progress_until_success() {
    let mock = Mock::new();
    mock_followed_deploy(
        &mock,
        &[
            deployment("d1", "pulling", false, None),
            deployment("d1", "succeeded", true, None),
        ],
        &[
            json!([event("pulling", "pulling nginx:2")]),
            json!([
                event("pulling", "pulling nginx:2"),
                event("succeeded", "live")
            ]),
        ],
    );
    let url = mock.start().await;

    let run = run(
        &url,
        &[
            "deploy",
            "shop/api",
            "-i",
            "nginx:2",
            "--follow",
            "--poll-interval",
            "1ms",
        ],
    )
    .await;
    let out = run.ok();
    assert_eq!(out.matches("pulling nginx:2").count(), 1, "{out}");
    assert!(out.contains("live"), "{out}");
    assert!(out.contains("Deployment d1 succeeded in 12s."), "{out}");
    assert_eq!(mock.requests_to("GET", "/deployments/d1").len(), 2);
}

#[tokio::test]
async fn deploy_follow_fails_when_the_deployment_fails() {
    let mock = Mock::new();
    mock_followed_deploy(
        &mock,
        &[deployment(
            "d1",
            "failed",
            true,
            Some("probe failed; rolled back"),
        )],
        &[json!([event("rolling_back", "probe failed")])],
    );
    let url = mock.start().await;

    let run = run(
        &url,
        &["deploy", "shop/api", "-i", "nginx:2", "-f", "--json"],
    )
    .await;
    let message = run.failure();
    assert!(matches!(run.result, Err(CliError::Failed(_))));
    assert!(
        message.contains("deployment d1 failed") && message.contains("rolled back"),
        "{message}"
    );
    // --json still prints the final deployment.
    let value: Value = serde_json::from_str(&run.out).unwrap();
    assert_eq!(value["status"], "failed");
}

#[tokio::test]
async fn deploy_follow_gives_up_after_the_timeout() {
    let mock = Mock::new();
    mock_followed_deploy(
        &mock,
        &[deployment("d1", "probing", false, None)],
        &[json!([])],
    );
    let url = mock.start().await;

    let run = run(
        &url,
        &[
            "deploy",
            "shop/api",
            "-i",
            "x",
            "-f",
            "--timeout",
            "20ms",
            "--poll-interval",
            "5ms",
        ],
    )
    .await;
    let message = run.failure();
    assert!(message.contains("still probing"), "{message}");
}

#[tokio::test]
async fn rollback_always_sends_a_json_body() {
    let mock = Mock::new();
    mock.on(
        "POST",
        "/projects/shop/services/api/rollback",
        vec![Reply::json(
            202,
            &json!({ "deployment_id": "d2", "status": "queued", "url": "/api/v1/deployments/d2" }),
        )],
    );
    let url = mock.start().await;

    run(&url, &["rollback", "shop/api"]).await.ok();
    run(&url, &["rollback", "shop/api", "--release", "r9"])
        .await
        .ok();
    let posted = mock.requests_to("POST", "/projects/shop/services/api/rollback");
    assert_eq!(posted[0].json(), json!({}));
    assert_eq!(posted[1].json(), json!({ "release_id": "r9" }));
}

#[tokio::test]
async fn api_errors_carry_the_status_and_message() {
    let mock = Mock::new();
    mock.on(
        "POST",
        "/projects/shop/services/api/deployments",
        vec![Reply::error(409, "a deployment is already running")],
    )
    .on("GET", "/projects", vec![Reply::error(401, "unauthorized")]);
    let url = mock.start().await;

    let run1 = run(&url, &["deploy", "shop/api", "-i", "x"]).await;
    assert_eq!(
        run1.failure(),
        "409 Conflict: a deployment is already running"
    );

    let run2 = run(&url, &["projects"]).await;
    assert_eq!(run2.failure(), "401 Unauthorized: unauthorized");
    let hint = run2.result.as_ref().unwrap_err().hint().unwrap();
    assert!(hint.contains("zefir login"), "{hint}");
}

#[tokio::test]
async fn deployments_list_and_show() {
    let mock = Mock::new();
    let mut recent = deployment("d1", "failed", true, Some("pull failed"));
    recent["service"] = json!({ "id": "s1", "project": "shop", "name": "api" });
    mock.on(
        "GET",
        "/deployments",
        vec![Reply::json(200, &json!([recent]))],
    )
    .on(
        "GET",
        "/projects/shop/services/api/deployments",
        vec![Reply::json(200, &json!([]))],
    )
    .on(
        "GET",
        "/deployments/d1",
        vec![Reply::json(200, &deployment("d1", "succeeded", true, None))],
    )
    .on(
        "GET",
        "/deployments/d1/events",
        vec![Reply::json(200, &json!([event("succeeded", "live")]))],
    );
    let url = mock.start().await;

    let run1 = run(&url, &["deployments", "list", "--limit", "5"]).await;
    let out = run1.ok();
    assert!(
        out.contains("shop/api") && out.contains("pull failed"),
        "{out}"
    );
    assert_eq!(mock.requests_to("GET", "/deployments")[0].query, "limit=5");

    let run2 = run(&url, &["deployments", "ls", "shop/api"]).await;
    assert_eq!(run2.ok(), "No deployments.\n");

    let run3 = run(&url, &["deployments", "show", "d1", "--json"]).await;
    let value: Value = serde_json::from_str(run3.ok()).unwrap();
    assert_eq!(value["deployment"]["status"], "succeeded");
    assert_eq!(value["events"][0]["message"], "live");

    let run4 = run(&url, &["deployments", "show", "d1"]).await;
    let out = run4.ok();
    assert!(out.contains("nginx@sha256:abc"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("Duration:") && l.ends_with(" 12s")),
        "{out}"
    );
}

#[tokio::test]
async fn logs_split_stdout_and_stderr_and_pass_the_query() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api/logs",
        vec![Reply::sse(
            ": keep-alive\n\n\
             event: log\ndata: {\"stream\":\"stdout\",\"line\":\"hello\",\"at\":0}\n\n\
             event: log\ndata: {\"stream\":\"stderr\",\"line\":\"oops\",\"at\":null}\n\n\
             event: end\ndata: {\"reason\":\"eof\"}\n\n",
        )],
    );
    let url = mock.start().await;

    let run1 = run(&url, &["logs", "shop/api", "-n", "5", "-t"]).await;
    assert_eq!(run1.ok(), "1970-01-01T00:00:00Z hello\n");
    assert_eq!(run1.err, "- oops\n");
    let request = &mock.requests_to("GET", "/projects/shop/services/api/logs")[0];
    assert_eq!(request.query, "follow=false&tail=5");

    let run2 = run(
        &url,
        &["logs", "shop/api", "--follow", "--since", "10m", "--json"],
    )
    .await;
    let lines: Vec<Value> = run2
        .ok()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["stream"], "stderr");
    let query = &mock.requests_to("GET", "/projects/shop/services/api/logs")[1].query;
    assert!(query.starts_with("follow=true&since="), "{query}");
}

#[tokio::test]
async fn logs_fail_on_an_error_end_or_a_cut_stream() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api/logs",
        vec![
            Reply::sse("event: end\ndata: {\"reason\":\"error\",\"error\":\"docker is gone\"}\n\n"),
            Reply::sse("event: log\ndata: {\"stream\":\"stdout\",\"line\":\"a\",\"at\":null}\n\n"),
        ],
    )
    .on(
        "GET",
        "/projects/shop/services/db/logs",
        vec![Reply::error(409, "service is not deployed yet")],
    );
    let url = mock.start().await;

    let failure = run(&url, &["logs", "shop/api"]).await.failure();
    assert!(failure.contains("docker is gone"), "{failure}");
    let cut = run(&url, &["logs", "shop/api"]).await;
    assert_eq!(cut.out, "a\n");
    assert!(cut.failure().contains("ended unexpectedly"));
    let conflict = run(&url, &["logs", "shop/db"]).await.failure();
    assert_eq!(conflict, "409 Conflict: service is not deployed yet");
}

#[tokio::test]
async fn secrets_list_and_unset_never_show_values() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api/secrets",
        vec![Reply::json(
            200,
            &json!([{ "key": "DATABASE_URL", "scope": "service", "value": "********",
                      "created_at": 0, "updated_at": 0 }]),
        )],
    )
    .on(
        "DELETE",
        "/projects/shop/secrets/API_KEY",
        vec![Reply::no_content()],
    );
    let url = mock.start().await;

    let out = run(&url, &["secrets", "list", "shop/api"]).await;
    assert!(out.ok().contains("DATABASE_URL"));
    assert!(!out.out.contains("********"));

    let unset = run(&url, &["secrets", "rm", "shop", "API_KEY"]).await;
    assert_eq!(unset.ok(), "Deleted API_KEY from shop.\n");
}

#[tokio::test]
async fn health_metrics_and_alerts() {
    let mock = Mock::new();
    let mut sick = health("s1", "shop", "api", "unhealthy");
    sick["crash_looping"] = json!(true);
    sick["last_error"] = json!("HTTP 500");
    mock.on("GET", "/health", vec![Reply::json(200, &json!([sick]))])
        .on(
            "GET",
            "/metrics/host",
            vec![Reply::json(
                200,
                &json!({ "subject": "host", "resolution": "raw", "points": [
                    { "at": 1, "values": {
                        "cpu_percent": { "avg": 10.0, "min": 10.0, "max": 10.0, "samples": 1 },
                        "memory_used_bytes": { "avg": 1024.0, "min": 1024.0, "max": 1024.0, "samples": 1 } } },
                    { "at": 2, "values": {
                        "cpu_percent": { "avg": 30.0, "min": 30.0, "max": 30.0, "samples": 1 } } }
                ]}),
            )],
        )
        .on(
            "GET",
            "/alerts",
            vec![Reply::json(
                200,
                &json!([{ "id": "a1", "kind": "service_down", "severity": "critical",
                          "status": "firing", "fingerprint": "f", "node": "local",
                          "service": { "id": "s1", "project": "shop", "name": "api" },
                          "title": "Service shop/api is down", "message": "m",
                          "created_at": 0, "resolved_at": null, "notified_at": null,
                          "suppressed": null }]),
            )],
        );
    let url = mock.start().await;

    let out = run(&url, &["health"]).await;
    assert!(out.ok().contains("unhealthy (crash loop)"), "{}", out.out);
    assert!(out.out.contains("HTTP 500"));

    let out = run(&url, &["metrics", "--since", "1h"]).await;
    let text = out.ok();
    let cpu = text.lines().find(|l| l.starts_with("cpu_percent")).unwrap();
    // LAST, MIN, AVG, MAX.
    assert_eq!(
        cpu.split_whitespace().collect::<Vec<_>>(),
        ["cpu_percent", "30.0%", "10.0%", "20.0%", "30.0%"]
    );
    assert!(text.contains("1.0 KiB"), "{text}");
    let query = &mock.requests_to("GET", "/metrics/host")[0].query;
    assert!(
        query.starts_with("from=") && query.contains("&to="),
        "{query}"
    );

    let out = run(&url, &["alerts", "list", "--open"]).await;
    assert!(out.ok().contains("Service shop/api is down"));
    assert_eq!(
        mock.requests_to("GET", "/alerts")[0].query,
        "limit=50&open=true"
    );
}

#[tokio::test]
async fn shedding_actions_print_the_status() {
    let status = json!({
        "enabled": true, "paused": true, "phase": "shedding_t3", "since": 0,
        "last_transition_at": 0,
        "last_action": { "kind": "stop", "at": 0,
                         "services": [{ "id": "s2", "project": "shop", "name": "batch" }] },
        "shed": [{ "id": "s2", "project": "shop", "name": "batch", "tier": "expendable", "since": 0 }],
        "pinned": [], "restored": [], "policy_source": "config"
    });
    let mock = Mock::new();
    mock.on("POST", "/shedding/pause", vec![Reply::json(200, &status)])
        .on(
            "GET",
            "/shedding/status",
            vec![Reply::error(503, "no agent attached")],
        );
    let url = mock.start().await;

    let out = run(&url, &["shedding", "pause"]).await;
    let text = out.ok();
    assert!(text.starts_with("Shedding paused"), "{text}");
    assert!(
        text.contains("shedding_t3") && text.contains("shop/batch"),
        "{text}"
    );

    let failure = run(&url, &["shedding", "status"]).await.failure();
    assert_eq!(failure, "503 Service Unavailable: no agent attached");
}

#[tokio::test]
async fn events_skip_metrics_unless_asked() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/events",
        vec![Reply::sse(
            "event: metrics\ndata: {\"node\":\"local\",\"at\":0,\"host\":{\"cpu_percent\":5.0},\"services\":[]}\n\n\
             event: node_liveness\ndata: {\"node\":\"local\",\"status\":\"lost\",\"at\":0}\n\n",
        )],
    );
    let url = mock.start().await;

    let out = run(&url, &["events"]).await;
    assert_eq!(
        out.ok(),
        "00:00:00  node_liveness         node local lost\n"
    );
    let out = run(&url, &["events", "--metrics", "--json"]).await;
    let lines: Vec<Value> = out
        .ok()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["event"], "metrics");
    assert_eq!(lines[1]["data"]["status"], "lost");
}

#[tokio::test]
async fn login_checks_the_token_before_saving_the_profile() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/auth/session",
        vec![
            Reply::error(401, "unauthorized"),
            Reply::json(
                200,
                &json!({ "kind": "token", "user": null, "token": { "id": "t1", "name": "laptop" },
                         "scopes": ["deploy"], "csrf_token": null, "expires_at": null }),
            ),
        ],
    );
    let url = mock.start().await;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("zefir").join("config.toml");
    let config = config.to_str().unwrap();

    let rejected = run_with_config(&url, config, &["--profile", "prod", "login"]).await;
    assert_eq!(rejected.failure(), "401 Unauthorized: unauthorized");
    assert!(!std::path::Path::new(config).exists());

    let accepted = run_with_config(&url, config, &["--profile", "prod", "login"]).await;
    assert!(
        accepted
            .ok()
            .contains("as token \"laptop\" (deploy). Saved profile \"prod\""),
        "{}",
        accepted.out
    );
    let saved = std::fs::read_to_string(config).unwrap();
    assert!(saved.contains("default_profile = \"prod\""), "{saved}");
    assert!(saved.contains(TOKEN), "{saved}");

    // The saved profile works without --url / --token.
    let whoami = run_argv(&["zefir", "--config", config, "whoami"]).await;
    let out = whoami.ok();
    assert!(out.contains("prod") && out.contains("laptop"), "{out}");
    assert!(!out.contains(TOKEN), "the token must be masked: {out}");

    // `config show` masks it too; `logout` forgets it.
    let show = run_argv(&["zefir", "--config", config, "config", "show"]).await;
    assert!(
        show.ok().contains("* prod") || show.out.contains("*  prod"),
        "{}",
        show.out
    );
    assert!(!show.out.contains(TOKEN));
    run_argv(&["zefir", "--config", config, "logout"])
        .await
        .ok();
    assert!(!std::fs::read_to_string(config).unwrap().contains(TOKEN));
}

#[tokio::test]
async fn config_use_and_remove_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        "[profiles.a]\nurl = \"http://a\"\n[profiles.b]\nurl = \"http://b\"\n",
    )
    .unwrap();
    let config = config.to_str().unwrap();

    run_argv(&["zefir", "--config", config, "config", "use", "b"])
        .await
        .ok();
    assert!(
        std::fs::read_to_string(config)
            .unwrap()
            .contains("default_profile = \"b\"")
    );
    let missing = run_argv(&["zefir", "--config", config, "config", "use", "c"]).await;
    assert!(missing.failure().contains("no profile \"c\""));

    run_argv(&["zefir", "--config", config, "config", "remove", "b"])
        .await
        .ok();
    let text = std::fs::read_to_string(config).unwrap();
    assert!(
        !text.contains("default_profile") && !text.contains("http://b"),
        "{text}"
    );
}
