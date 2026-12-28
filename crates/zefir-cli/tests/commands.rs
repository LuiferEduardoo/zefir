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

/// The `shop` project, without a display name.
fn shop() -> Value {
    json!({ "id": "p1", "name": "shop", "display_name": null, "internal_network": false, "created_at": 0 })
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
    .on("GET", "/projects/shop", vec![Reply::json(200, &shop())])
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
    let mut api = service("s1", "api", "nginx:1");
    api["volumes"] = json!([
        { "source": "pgdata", "target": "/var/lib/data", "read_only": false },
        { "source": "/etc/localtime", "target": "/etc/localtime", "read_only": true }
    ]);
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api",
        vec![Reply::json(200, &api)],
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
    assert!(
        out.contains("pgdata:/var/lib/data, /etc/localtime:/etc/localtime:ro"),
        "{out}"
    );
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

// --- Multi-server ---------------------------------------------------------------

fn node(name: &str, status: &str, tags: &[&str]) -> Value {
    json!({
        "id": format!("n-{name}"), "name": name, "tags": tags, "status": status,
        "local": name == "local", "agent_version": "0.1.0",
        "last_seen_at": 1_767_225_600_000_i64,
        "cert_fingerprint": "9c0e5f00aa11bb22cc33dd44", "cert_not_after": 1_769_817_600_000_i64,
        "created_at": 1_767_225_000_000_i64,
        "connected": status == "online",
        "heartbeat": { "status": "online", "last_seen": 1_767_225_600_000_i64 }
    })
}

#[tokio::test]
async fn nodes_list_show_tags_and_revoke() {
    let mut detail = node("edge-1", "online", &["eu", "prod"]);
    detail["services"] = json!([{ "id": "s1", "project": "shop", "name": "api" }]);
    let mut revoked = node("edge-1", "revoked", &["eu"]);
    revoked.as_object_mut().unwrap().remove("connected");
    revoked.as_object_mut().unwrap().remove("heartbeat");
    let mut tagged = revoked.clone();
    tagged["status"] = json!("online");
    tagged["tags"] = json!(["arm64", "eu"]);
    let mock = Mock::new();
    mock.on(
        "GET",
        "/nodes",
        vec![Reply::json(
            200,
            &json!([
                node("edge-1", "online", &["eu"]),
                node("edge-2", "offline", &[])
            ]),
        )],
    )
    .on("GET", "/nodes/edge-1", vec![Reply::json(200, &detail)])
    .on("PUT", "/nodes/edge-1/tags", vec![Reply::json(200, &tagged)])
    .on("DELETE", "/nodes/edge-1", vec![Reply::json(200, &revoked)]);
    let url = mock.start().await;

    let out = run(&url, &["nodes", "list"]).await;
    let text = out.ok();
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].starts_with("NAME") && lines[0].contains("CONNECTED"),
        "{text}"
    );
    assert!(
        lines[1].starts_with("edge-1") && lines[1].contains("yes"),
        "{text}"
    );
    assert!(
        lines[1].contains("eu") && lines[1].contains("0.1.0"),
        "{text}"
    );
    assert!(
        lines[2].starts_with("edge-2") && lines[2].contains("offline"),
        "{text}"
    );

    let out = run(&url, &["nodes", "show", "edge-1"]).await;
    let text = out.ok();
    assert!(text.contains("eu, prod"), "{text}");
    assert!(
        text.contains("Services:") && text.contains("shop/api"),
        "{text}"
    );

    let out = run(&url, &["nodes", "tags", "set", "edge-1", "arm64", "eu"]).await;
    assert_eq!(out.ok(), "Tags of node edge-1 set to: arm64, eu.\n");
    run(&url, &["nodes", "tags", "set", "edge-1", "--clear"])
        .await
        .ok();
    let puts = mock.requests_to("PUT", "/nodes/edge-1/tags");
    assert_eq!(puts[0].json(), json!({ "tags": ["arm64", "eu"] }));
    assert_eq!(puts[1].json(), json!({ "tags": [] }));

    let out = run(&url, &["nodes", "revoke", "edge-1"]).await;
    assert!(out.ok().starts_with("Revoked node edge-1"), "{}", out.out);
    assert_eq!(mock.requests_to("DELETE", "/nodes/edge-1").len(), 1);
}

#[tokio::test]
async fn nodes_token_create_list_and_delete() {
    let token = json!({
        "id": "t1", "node_name": "edge-3", "tags": ["eu"], "created_by": null,
        "created_at": 1_767_225_600_000_i64, "expires_at": 1_767_226_500_000_i64,
        "used_at": null, "node_id": null
    });
    let mut created = token.clone();
    created["token"] = json!("zfe_secret");
    created["ca_sha256"] = json!("3b1f");
    created["grpc_url"] = json!("https://cp.example.com:8444");
    created["install_command"] = json!(
        "zefir-agent enroll --cp https://cp.example.com:8444 --token zfe_secret --ca-sha256 3b1f"
    );
    let mut no_url = created.clone();
    no_url["grpc_url"] = Value::Null;
    no_url["install_command"] = Value::Null;
    let mock = Mock::new();
    mock.on(
        "POST",
        "/nodes/enroll-tokens",
        vec![Reply::json(201, &created), Reply::json(201, &no_url)],
    )
    .on(
        "GET",
        "/nodes/enroll-tokens",
        vec![Reply::json(200, &json!([token]))],
    )
    .on(
        "DELETE",
        "/nodes/enroll-tokens/t1",
        vec![Reply::no_content()],
    );
    let url = mock.start().await;

    let out = run(
        &url,
        &[
            "nodes", "token", "create", "--name", "edge-3", "--tag", "eu", "--ttl", "15m",
        ],
    )
    .await;
    let text = out.ok();
    assert!(text.contains("zfe_secret"), "{text}");
    assert!(
        text.contains("zefir-agent enroll --cp https://cp.example.com:8444"),
        "{text}"
    );
    let posted = mock.requests_to("POST", "/nodes/enroll-tokens");
    assert_eq!(
        posted[0].json(),
        json!({ "name": "edge-3", "tags": ["eu"], "ttl_secs": 900 })
    );

    // Without a gRPC URL the command is printed with a placeholder.
    let out = run(&url, &["nodes", "token", "create"]).await;
    let text = out.ok();
    assert!(text.contains("https://<control-plane>:8444"), "{text}");
    assert_eq!(
        mock.requests_to("POST", "/nodes/enroll-tokens")[1].json(),
        json!({ "tags": [] })
    );

    let out = run(&url, &["nodes", "token", "list"]).await;
    let text = out.ok();
    assert!(text.contains("t1") && text.contains("edge-3"), "{text}");
    assert!(!text.contains("zfe_"), "{text}");

    let out = run(&url, &["nodes", "token", "rm", "t1"]).await;
    assert_eq!(out.ok(), "Deleted enrollment token t1.\n");
}

#[tokio::test]
async fn node_options_reach_the_node_routes() {
    let status = json!({
        "enabled": true, "paused": false, "phase": "normal", "since": 0,
        "last_transition_at": 0, "last_action": null, "shed": [], "pinned": [],
        "restored": [], "policy_source": "config"
    });
    let series = json!({ "subject": "host", "resolution": "raw", "points": [] });
    let mock = Mock::new();
    mock.on(
        "POST",
        "/projects/shop/services/api/restart",
        vec![Reply::no_content()],
    )
    .on(
        "GET",
        "/projects/shop/services/api/health",
        vec![Reply::json(200, &health("s1", "shop", "api", "healthy"))],
    )
    .on(
        "GET",
        "/nodes/edge-1/health",
        vec![Reply::json(
            200,
            &json!([health("s1", "shop", "api", "healthy")]),
        )],
    )
    .on(
        "GET",
        "/nodes/edge-1/metrics",
        vec![Reply::json(200, &series)],
    )
    .on(
        "GET",
        "/projects/shop/services/api/metrics",
        vec![Reply::json(200, &series)],
    )
    .on(
        "GET",
        "/nodes/edge-1/shedding/status",
        vec![Reply::json(200, &status)],
    )
    .on(
        "POST",
        "/nodes/edge-1/shedding/pause",
        vec![Reply::json(200, &status)],
    );
    let url = mock.start().await;

    let out = run(&url, &["restart", "shop/api", "--node", "edge-1"]).await;
    assert_eq!(out.ok(), "Restarted shop/api on edge-1.\n");
    assert_eq!(
        mock.requests_to("POST", "/projects/shop/services/api/restart")[0].query,
        "node=edge-1"
    );

    let out = run(&url, &["health", "shop/api", "--node", "edge-1"]).await;
    assert!(out.ok().contains("Node:"), "{}", out.out);
    assert_eq!(
        mock.requests_to("GET", "/projects/shop/services/api/health")[0].query,
        "node=edge-1"
    );
    let out = run(&url, &["health", "--node", "edge-1"]).await;
    assert!(out.ok().contains("shop/api"), "{}", out.out);

    let out = run(&url, &["metrics", "--node", "edge-1"]).await;
    assert!(out.ok().contains("host edge-1"), "{}", out.out);
    let out = run(&url, &["metrics", "shop/api", "--node", "edge-1"]).await;
    assert!(out.ok().contains("shop/api on edge-1"), "{}", out.out);
    assert_eq!(
        mock.requests_to("GET", "/projects/shop/services/api/metrics")[0].query,
        "node=edge-1"
    );

    let out = run(&url, &["shedding", "status", "--node", "edge-1"]).await;
    assert!(out.ok().contains("edge-1"), "{}", out.out);
    let out = run(&url, &["shedding", "--node", "edge-1", "pause"]).await;
    assert!(out.ok().starts_with("Shedding paused"), "{}", out.out);
    assert_eq!(
        mock.requests_to("POST", "/nodes/edge-1/shedding/pause")
            .len(),
        1
    );
}

#[tokio::test]
async fn specify_a_node_errors_are_shown_as_is_with_a_hint() {
    let message = "service `api` runs on 2 nodes (edge-1, edge-2): specify a node";
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api/health",
        vec![Reply::error(400, message)],
    );
    let url = mock.start().await;

    let out = run(&url, &["health", "shop/api"]).await;
    assert_eq!(out.failure(), format!("400 Bad Request: {message}"));
    let hint = out.result.as_ref().unwrap_err().hint().unwrap();
    assert!(hint.contains("--node"), "{hint}");
}

#[tokio::test]
async fn ps_and_services_show_on_a_fleet() {
    let mut api = service("s1", "api", "nginx:1");
    api["placement"] = json!("tags:prod");
    api["instances"] = json!([
        { "node": "edge-1", "state": "running", "health": "healthy" },
        { "node": "edge-2", "state": "offline", "health": null }
    ]);
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services",
        vec![Reply::json(200, &json!([service("s1", "api", "nginx:1")]))],
    )
    .on("GET", "/projects/shop", vec![Reply::json(200, &shop())])
    .on(
        "GET",
        "/health",
        vec![Reply::error(
            400,
            "2 nodes are attached and none runs the Control Plane: specify a node",
        )],
    )
    .on(
        "GET",
        "/projects/shop/services/api",
        vec![Reply::json(200, &api)],
    );
    let url = mock.start().await;

    // No default node: no health column, but the listing works.
    let out = run(&url, &["ps", "shop"]).await;
    assert!(out.ok().contains("shop/api"), "{}", out.out);

    let out = run(&url, &["services", "show", "shop/api"]).await;
    let text = out.ok();
    assert!(text.contains("tags:prod"), "{text}");
    assert!(text.contains("per node, below"), "{text}");
    let edge2 = text.lines().find(|l| l.starts_with("edge-2")).unwrap();
    assert!(edge2.contains("offline"), "{text}");
    // One health per node: the service health route is not asked.
    assert!(
        mock.requests_to("GET", "/projects/shop/services/api/health")
            .is_empty()
    );
}

#[tokio::test]
async fn deploy_and_rollback_send_targets() {
    let accepted =
        json!({ "deployment_id": "d1", "status": "queued", "url": "/api/v1/deployments/d1" });
    let mock = Mock::new();
    mock.on(
        "POST",
        "/projects/shop/services/api/deployments",
        vec![Reply::json(202, &accepted)],
    )
    .on(
        "POST",
        "/projects/shop/services/api/rollback",
        vec![Reply::json(202, &accepted)],
    );
    let url = mock.start().await;

    run(
        &url,
        &[
            "deploy",
            "shop/api",
            "-i",
            "nginx:2",
            "--target",
            "node=edge-1",
            "--target",
            "node=edge-2",
            "--target",
            "tag=eu",
        ],
    )
    .await
    .ok();
    assert_eq!(
        mock.requests_to("POST", "/projects/shop/services/api/deployments")[0].json(),
        json!({ "image": "nginx:2",
                "targets": { "nodes": ["edge-1", "edge-2"], "tags": ["eu"] } })
    );
    run(&url, &["rollback", "shop/api", "--target", "tag=eu"])
        .await
        .ok();
    assert_eq!(
        mock.requests_to("POST", "/projects/shop/services/api/rollback")[0].json(),
        json!({ "targets": { "nodes": [], "tags": ["eu"] } })
    );
}

fn rollout_deployment(id: &str, node: &str, status: &str, error: Option<&str>) -> Value {
    let finished = matches!(status, "succeeded" | "failed");
    let mut d = deployment(id, status, finished, error);
    d["node"] = json!(node);
    d
}

fn rollout(status: &str, deployments: &[Value]) -> Value {
    json!({
        "id": "r1", "status": status,
        "service": { "id": "s1", "project": "shop", "name": "api" },
        "release_id": "r1", "image": "nginx@sha256:abc", "trigger": "manual",
        "started_at": 1_767_225_600_000_i64,
        "finished_at": if status == "running" { Value::Null } else { json!(1_767_225_620_000_i64) },
        "deployments": deployments
    })
}

fn mock_rollout(mock: &Mock, states: &[Value]) {
    mock.on(
        "POST",
        "/projects/shop/services/api/deployments",
        vec![Reply::json(
            202,
            &json!({
                "deployment_id": "d1", "status": "queued", "url": "/api/v1/deployments/d1",
                "rollout": { "id": "r1", "status": "running", "url": "/api/v1/rollouts/r1",
                  "deployments": [
                    { "deployment_id": "d1", "node": "edge-1", "status": "queued", "error": null,
                      "url": "/api/v1/deployments/d1" },
                    { "deployment_id": "d2", "node": "edge-2", "status": "queued", "error": null,
                      "url": "/api/v1/deployments/d2" }
                  ] }
            }),
        )],
    )
    .on(
        "GET",
        "/rollouts/r1",
        states.iter().map(|s| Reply::json(200, s)).collect(),
    )
    .on(
        "GET",
        "/deployments/d1/events",
        vec![
            Reply::json(200, &json!([event("pulling", "pulling nginx:2")])),
            Reply::json(
                200,
                &json!([
                    event("pulling", "pulling nginx:2"),
                    event("succeeded", "live")
                ]),
            ),
        ],
    )
    .on(
        "GET",
        "/deployments/d2/events",
        vec![
            Reply::json(200, &json!([event("queued", "queued on node edge-2")])),
            Reply::json(
                200,
                &json!([
                    event("queued", "queued on node edge-2"),
                    event("failed", "probe failed")
                ]),
            ),
        ],
    );
}

#[tokio::test]
async fn deploy_follow_follows_every_node_until_the_rollout_finishes() {
    let mock = Mock::new();
    mock_rollout(
        &mock,
        &[
            rollout(
                "running",
                &[
                    rollout_deployment("d1", "edge-1", "pulling", None),
                    rollout_deployment("d2", "edge-2", "queued", None),
                ],
            ),
            rollout(
                "running",
                &[
                    rollout_deployment("d1", "edge-1", "succeeded", None),
                    rollout_deployment("d2", "edge-2", "probing", None),
                ],
            ),
            rollout(
                "partial",
                &[
                    rollout_deployment("d1", "edge-1", "succeeded", None),
                    rollout_deployment("d2", "edge-2", "failed", Some("probe failed")),
                ],
            ),
        ],
    );
    let url = mock.start().await;

    let out = run(
        &url,
        &[
            "deploy",
            "shop/api",
            "-i",
            "nginx:2",
            "-f",
            "--poll-interval",
            "1ms",
        ],
    )
    .await;
    let message = out.failure();
    assert!(
        message.contains("rollout r1 partial")
            && message.contains("1 of 2 deployments failed")
            && message.contains("edge-2: probe failed"),
        "{message}"
    );
    let text = &out.out;
    assert!(
        text.contains("Rollout r1 of shop/api (nginx:2) on 2 nodes"),
        "{text}"
    );
    // Each node's events, once each, tagged with the node.
    assert_eq!(text.matches("pulling nginx:2").count(), 1, "{text}");
    let pulled = text
        .lines()
        .find(|l| l.contains("pulling nginx:2"))
        .unwrap();
    assert!(pulled.contains("edge-1"), "{text}");
    assert!(
        text.contains("Deployment d1 on edge-1 succeeded in 12s."),
        "{text}"
    );
    assert!(text.contains("Deployment d2 on edge-2 failed"), "{text}");
    // d1's events are not read again once it finished.
    assert_eq!(mock.requests_to("GET", "/deployments/d1/events").len(), 2);
    assert_eq!(mock.requests_to("GET", "/rollouts/r1").len(), 3);
}

#[tokio::test]
async fn deploy_follow_succeeds_when_every_node_succeeds() {
    let mock = Mock::new();
    mock_rollout(
        &mock,
        &[rollout(
            "succeeded",
            &[
                rollout_deployment("d1", "edge-1", "succeeded", None),
                rollout_deployment("d2", "edge-2", "succeeded", None),
            ],
        )],
    );
    let url = mock.start().await;

    let out = run(&url, &["deploy", "shop/api", "-i", "nginx:2", "--follow"]).await;
    assert!(
        out.ok().contains("Rollout r1 succeeded on 2 nodes in 20s."),
        "{}",
        out.out
    );

    // --json prints the final rollout only.
    let out = run(
        &url,
        &["deploy", "shop/api", "-i", "nginx:2", "-f", "--json"],
    )
    .await;
    let value: Value = serde_json::from_str(out.ok()).unwrap();
    assert_eq!(value["status"], "succeeded");
    assert_eq!(value["deployments"][1]["node"], "edge-2");

    // Without --follow: the nodes and how to follow.
    let out = run(&url, &["deploy", "shop/api", "-i", "nginx:2"]).await;
    let text = out.ok();
    assert!(
        text.contains("edge-2") && text.contains("zefir rollouts show r1"),
        "{text}"
    );
    let out = run(&url, &["rollouts", "show", "r1"]).await;
    let text = out.ok();
    let edge2 = text.lines().find(|l| l.starts_with("edge-2")).unwrap();
    assert!(
        edge2.contains("d2") && edge2.contains("succeeded"),
        "{text}"
    );
}

#[tokio::test]
async fn merged_logs_name_the_node_on_a_fleet() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/nodes",
        vec![Reply::json(
            200,
            &json!([
                node("edge-1", "online", &[]),
                node("edge-2", "online", &[]),
                node("old", "revoked", &[])
            ]),
        )],
    )
    .on(
        "GET",
        "/projects/shop/services/api/logs",
        vec![Reply::sse(
            "event: log\ndata: {\"node\":\"edge-1\",\"stream\":\"stdout\",\"line\":\"hello\",\"at\":0}\n\n\
             event: log\ndata: {\"node\":\"edge-2\",\"stream\":\"stderr\",\"line\":\"[zefir] the node is offline: its lines are missing\",\"at\":null}\n\n\
             event: end\ndata: {\"reason\":\"eof\"}\n\n",
        )],
    );
    let url = mock.start().await;

    let out = run(&url, &["logs", "shop/api"]).await;
    assert_eq!(out.ok(), "[edge-1] hello\n");
    assert_eq!(
        out.err,
        "[edge-2] [zefir] the node is offline: its lines are missing\n"
    );

    // One node: no prefix, and the node is passed on.
    let out = run(&url, &["logs", "shop/api", "--node", "edge-1"]).await;
    assert_eq!(out.ok(), "hello\n");
    let requests = mock.requests_to("GET", "/projects/shop/services/api/logs");
    assert_eq!(requests[1].query, "follow=false&node=edge-1");
}

#[tokio::test]
async fn projects_list_and_ps_show_the_display_name() {
    let mut shop = shop();
    shop["display_name"] = json!("Online Shop");
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects",
        vec![Reply::json(
            200,
            &json!([
                { "id": "p0", "name": "blog", "internal_network": true, "created_at": 0 },
                shop
            ]),
        )],
    )
    .on(
        "GET",
        "/projects/blog/services",
        vec![Reply::json(200, &json!([]))],
    )
    .on(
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

    let out = run(&url, &["projects", "list"]).await;
    let lines: Vec<&str> = out.ok().lines().collect();
    assert!(
        lines[0].starts_with("NAME") && lines[0].contains("DISPLAY NAME"),
        "{}",
        out.out
    );
    assert!(
        lines[1].starts_with("blog") && lines[1].contains(" - "),
        "{}",
        out.out
    );
    assert!(
        lines[2].starts_with("shop") && lines[2].contains("Online Shop"),
        "{}",
        out.out
    );
    // `projects` alone still lists.
    assert_eq!(run(&url, &["projects"]).await.ok(), out.out);

    let out = run(&url, &["ps"]).await;
    let row = out
        .ok()
        .lines()
        .find(|l| l.starts_with("shop/api"))
        .unwrap();
    assert!(row.contains("Online Shop"), "{}", out.out);
}

#[tokio::test]
async fn projects_rename_patches_the_display_name() {
    let mut renamed = shop();
    renamed["display_name"] = json!("Online Shop");
    let mock = Mock::new();
    mock.on(
        "PATCH",
        "/projects/shop",
        vec![Reply::json(200, &renamed), Reply::json(200, &shop())],
    );
    let url = mock.start().await;

    let out = run(&url, &["projects", "rename", "shop", "Online Shop"]).await;
    assert_eq!(out.ok(), "Project shop is now shown as \"Online Shop\".\n");
    let out = run(&url, &["projects", "rename", "shop", "--clear"]).await;
    assert!(
        out.ok().contains("Removed the display name of shop"),
        "{}",
        out.out
    );

    let patches = mock.requests_to("PATCH", "/projects/shop");
    assert_eq!(patches[0].json(), json!({ "display_name": "Online Shop" }));
    assert_eq!(patches[1].json(), json!({ "display_name": null }));

    // A name or --clear is required, not both.
    assert!(Cli::try_parse_from(["zefir", "projects", "rename", "shop"]).is_err());
    assert!(Cli::try_parse_from(["zefir", "projects", "rename", "shop", "X", "--clear"]).is_err());
}

#[tokio::test]
async fn registries_list_and_remove() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/registries",
        vec![
            Reply::json(
                200,
                &json!([{ "host": "ghcr.io", "username": "acme-bot",
                          "created_at": 0, "updated_at": 0 }]),
            ),
            Reply::json(200, &json!([])),
        ],
    )
    .on(
        "DELETE",
        "/registries/registry.example.com:5000",
        vec![Reply::no_content()],
    );
    let url = mock.start().await;

    let out = run(&url, &["registries", "list"]).await;
    let text = out.ok();
    assert!(text.contains("HOST") && text.contains("ghcr.io") && text.contains("acme-bot"));
    let empty = run(&url, &["registries", "ls"]).await;
    assert!(empty.ok().contains("No registry credentials"));

    let removed = run(&url, &["registries", "rm", "registry.example.com:5000"]).await;
    assert_eq!(
        removed.ok(),
        "Removed the credential of registry.example.com:5000.\n"
    );
}

#[test]
fn registries_add_never_takes_the_password_as_an_argument() {
    // There is no `--password` flag: a value would land in the shell history.
    let err = Cli::try_parse_from([
        "zefir",
        "registries",
        "add",
        "ghcr.io",
        "--username",
        "bot",
        "--password",
        "ghp_x",
    ])
    .unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    // The username is required.
    assert!(Cli::try_parse_from(["zefir", "registries", "add", "ghcr.io"]).is_err());
}

fn template(id: &str, name: &str, category: &str, needs_domain: bool) -> Value {
    json!({
        "id": id, "name": name, "category": category,
        "description": { "en": format!("{name} in one sentence."), "es": "…" },
        "notes": { "en": "Sign up first.", "es": "…" },
        "website": "https://example.com", "docs": "https://example.com/docs",
        "tags": ["sql"], "needs_domain": needs_domain,
        "inputs": [], "secrets": ["db_password"],
        "services": [
            { "name": "db", "image": "postgres:18.7", "port": 5432, "public": false,
              "depends_on": [], "connection": "postgresql" }
        ]
    })
}

#[tokio::test]
async fn catalog_list_filters_and_show_prints_services() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/templates",
        vec![Reply::json(
            200,
            &json!([
                template("postgresql", "PostgreSQL", "database", false),
                template("wordpress", "WordPress", "cms", true),
            ]),
        )],
    )
    .on(
        "GET",
        "/templates/postgresql",
        vec![Reply::json(
            200,
            &template("postgresql", "PostgreSQL", "database", false),
        )],
    );
    let url = mock.start().await;

    let all = run(&url, &["catalog", "list"]).await;
    let text = all.ok();
    assert!(
        text.contains("postgresql") && text.contains("wordpress"),
        "{text}"
    );
    let dbs = run(&url, &["catalog", "ls", "--category", "database"]).await;
    assert!(!dbs.ok().contains("wordpress"));
    let search = run(&url, &["catalog", "list", "--search", "WORDP"]).await;
    let text = search.ok();
    assert!(
        text.contains("wordpress") && !text.contains("postgresql"),
        "{text}"
    );
    let none = run(&url, &["catalog", "list", "-s", "zzz"]).await;
    assert!(none.ok().contains("No template matches"));

    let show = run(&url, &["catalog", "show", "postgresql"]).await;
    let text = show.ok();
    assert!(text.contains("PostgreSQL (postgresql)"), "{text}");
    assert!(text.contains("every service stays internal"), "{text}");
    assert!(
        text.contains("postgres:18.7") && text.contains("internal"),
        "{text}"
    );
    assert!(text.contains("Sign up first."), "{text}");
}

#[tokio::test]
async fn catalog_deploy_sends_the_inputs_prints_secrets_once_and_follows() {
    let mut db = service("s1", "db", "postgres:18.7");
    db["port"] = Value::Null;
    db["connection"] = json!({
        "scheme": "postgresql", "host": "db", "port": 5432, "username": "app",
        "database": "app", "params": null,
        "url": "postgresql://app:<password>@db:5432/app",
        "password_secret": "POSTGRES_PASSWORD", "url_secret": "DB_URL"
    });
    let mock = Mock::new();
    mock.on(
        "POST",
        "/templates/pgadmin/instantiate",
        vec![Reply::json(
            201,
            &json!({
                "project": { "name": "pga", "display_name": "pgAdmin", "created_at": 0 },
                "services": [db],
                "secrets": [{ "name": "admin_password", "value": "S3cretValue",
                              "used_by": ["pgadmin/PGADMIN_DEFAULT_PASSWORD"] }],
                "deploy_order": [["db"]]
            }),
        )],
    )
    .on(
        "GET",
        "/projects/pga/services/db/deployments",
        vec![
            Reply::json(200, &json!([])),
            Reply::json(200, &json!([deployment("d1", "probing", false, None)])),
            Reply::json(200, &json!([deployment("d1", "succeeded", true, None)])),
        ],
    );
    let url = mock.start().await;

    let out = run(
        &url,
        &[
            "catalog",
            "deploy",
            "pgadmin",
            "pga",
            "--domain",
            "pga.example.com",
            "--node",
            "edge-1",
            "-i",
            "admin_email=ops@example.com",
            "--follow",
            "--poll-interval",
            "1ms",
        ],
    )
    .await;
    let text = out.ok();
    let sent = &mock.requests_to("POST", "/templates/pgadmin/instantiate")[0];
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(
        body,
        json!({ "project": "pga", "domain": "pga.example.com", "node": "edge-1",
                "inputs": { "admin_email": "ops@example.com" } })
    );
    assert_eq!(text.matches("S3cretValue").count(), 1, "{text}");
    assert!(text.contains("shown only now"), "{text}");
    assert!(
        text.contains("postgresql://app:<password>@db:5432/app"),
        "{text}"
    );
    assert!(
        text.contains("db: waiting") && text.contains("db: succeeded"),
        "{text}"
    );
    assert!(text.contains("Every service of pga is deployed."), "{text}");

    let bad = run(
        &url,
        &["catalog", "deploy", "pgadmin", "pga", "-i", "novalue"],
    )
    .await;
    assert!(bad.failure().contains("key=value"));
}

fn update_status(status: &str, request: Option<&str>) -> Value {
    json!({
        "current_version": "0.2.0", "status": status, "available": status == "available",
        "latest": { "version": "0.3.0", "name": "Zefir 0.3.0", "notes": "## Notes",
                    "url": "https://github.com/LuiferEduardoo/zefir/releases/tag/v0.3.0",
                    "published_at": "2027-01-05T10:00:00Z", "installable": true },
        "checked_at": 1_767_225_600_000_i64, "check_error": null, "check_enabled": true,
        "settings": { "mode": "notify", "window": { "start": "03:00", "end": "05:00" } },
        "next_window_at": null, "updater_installed": true,
        "request": request.map(|v| json!({ "version": v, "requested_at": 1_767_225_600_000_i64 })),
        "last_run": { "id": "1-1", "from": "0.1.0", "to": "0.2.0", "phase": "succeeded",
                      "error": null, "started_at": 0, "updated_at": 0 },
        "skipped_version": null,
        "agents": [
            { "node": "edge-1", "version": "0.2.0", "state": "up_to_date", "error": null },
            { "node": "edge-2", "version": null, "state": "offline", "error": null }
        ],
        "agents_updating": false
    })
}

#[tokio::test]
async fn update_status_and_check_show_versions_settings_and_agents() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/update",
        vec![Reply::json(200, &update_status("available", None))],
    )
    .on(
        "POST",
        "/update/check",
        vec![Reply::json(200, &update_status("up_to_date", None))],
    );
    let url = mock.start().await;

    let out = run(&url, &["update", "status"]).await;
    let text = out.ok();
    for expected in [
        "Current version:  0.2.0",
        "Status:           update available: 0.3.0",
        "Latest release:   0.3.0 (Zefir 0.3.0, published 2027-01-05T10:00:00Z)",
        "Mode:             notify (window 03:00-05:00 UTC)",
        "Updater:          installed",
        "Last update:      0.1.0 -> 0.2.0: succeeded",
        "edge-2",
        "offline",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    let checked = run(&url, &["update", "check"]).await;
    assert!(checked.ok().contains("Status:           up to date"));
    assert_eq!(mock.requests_to("POST", "/update/check").len(), 1);
}

#[tokio::test]
async fn update_apply_needs_a_confirmation_and_posts() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/update",
        vec![Reply::json(200, &update_status("available", None))],
    )
    .on(
        "POST",
        "/update/apply",
        vec![Reply::json(202, &update_status("available", Some("0.3.0")))],
    );
    let url = mock.start().await;

    // No terminal in tests: refused without --yes, nothing posted.
    let refused = run(&url, &["update", "apply"]).await;
    assert!(refused.failure().contains("--yes"));
    assert!(mock.requests_to("POST", "/update/apply").is_empty());

    let applied = run(&url, &["update", "apply", "--yes"]).await;
    assert!(
        applied.ok().contains("Update to 0.3.0 requested"),
        "{}",
        applied.out
    );
    assert_eq!(mock.requests_to("POST", "/update/apply").len(), 1);
}

#[tokio::test]
async fn update_apply_when_up_to_date_changes_nothing() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/update",
        vec![Reply::json(200, &update_status("up_to_date", None))],
    );
    let url = mock.start().await;
    let out = run(&url, &["update", "apply", "--yes"]).await;
    assert!(out.ok().contains("Zefir 0.2.0 is up to date"));
    assert!(mock.requests_to("POST", "/update/apply").is_empty());
}

#[tokio::test]
async fn update_settings_merge_and_validate() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/update",
        vec![Reply::json(200, &update_status("up_to_date", None))],
    )
    .on(
        "PUT",
        "/update/settings",
        vec![Reply::json(
            200,
            &json!({ "mode": "automatic", "window": { "start": "03:00", "end": "05:00" } }),
        )],
    );
    let url = mock.start().await;

    let out = run(&url, &["update", "settings", "--mode", "automatic"]).await;
    assert_eq!(out.ok(), "Updates: automatic (window 03:00-05:00 UTC).\n");
    let sent = mock.requests_to("PUT", "/update/settings");
    assert_eq!(
        sent[0].json(),
        json!({ "mode": "automatic", "window": { "start": "03:00", "end": "05:00" } }),
        "the window is kept"
    );

    for bad in [["--mode", "always"], ["--window", "3-5"]] {
        let mut args = vec!["update", "settings"];
        args.extend_from_slice(&bad);
        let failed = run(&url, &args).await;
        assert!(failed.result.is_err(), "{bad:?}");
    }
    assert_eq!(mock.requests_to("PUT", "/update/settings").len(), 1);

    let shown = run(&url, &["update", "settings"]).await;
    assert_eq!(shown.ok(), "Mode: notify (window 03:00-05:00 UTC)\n");
}

fn build(id: &str, status: &str, rollout: Option<&str>, error: Option<&str>) -> Value {
    json!({
        "id": id, "service_id": "s1", "status": status, "trigger": "manual",
        "commit": { "sha": "0123456789abcdef0123456789abcdef01234567", "short_sha": "0123456789ab",
                    "message": "feat: ship it\n\nbody", "author": "Ada" },
        "branch": "main", "deploy": true,
        "image": "zefir-build/shop/api:0123456789ab", "image_id": "sha256:abc",
        "release_id": null, "rollout_id": rollout, "error": error,
        "created_at": 1_767_225_600_000_i64, "started_at": 1_767_225_601_000_i64,
        "finished_at": 1_767_225_631_000_i64
    })
}

#[tokio::test]
async fn deploy_from_git_queues_a_build_of_the_branch_or_a_commit() {
    let mock = Mock::new();
    mock.on(
        "POST",
        "/projects/shop/services/api/builds",
        vec![Reply::json(202, &build("b1", "queued", None, None))],
    );
    let url = mock.start().await;

    let out = run(&url, &["deploy", "shop/api", "--from-git"]).await;
    let text = out.ok();
    assert!(
        text.contains("Build b1 of shop/api (0123456789ab feat: ship it) is queued")
            && text.contains("zefir builds logs b1"),
        "{text}"
    );
    run(
        &url,
        &[
            "deploy",
            "shop/api",
            "--from-git",
            "--commit",
            "abc123",
            "--no-deploy",
        ],
    )
    .await
    .ok();
    let bodies: Vec<Value> = mock
        .requests_to("POST", "/projects/shop/services/api/builds")
        .iter()
        .map(support::Recorded::json)
        .collect();
    assert_eq!(bodies[0], json!({ "deploy": true }));
    assert_eq!(bodies[1], json!({ "deploy": false, "commit": "abc123" }));

    // `--image` and `--from-git` exclude each other; `--commit` needs `--from-git`.
    for argv in [
        ["zefir", "deploy", "shop/api", "--from-git", "--image", "x"].as_slice(),
        ["zefir", "deploy", "shop/api", "--commit", "abc"].as_slice(),
    ] {
        assert!(Cli::try_parse_from(argv).is_err(), "{argv:?}");
    }
}

#[tokio::test]
async fn deploy_from_git_follow_streams_the_build_then_follows_the_rollout() {
    let mock = Mock::new();
    mock.on(
        "POST",
        "/projects/shop/services/api/builds",
        vec![Reply::json(202, &build("b1", "queued", None, None))],
    )
    .on(
        "GET",
        "/builds/b1/logs",
        vec![Reply::sse(
            "event: log\ndata: {\"line\":\"#1 [1/2] FROM node:22\"}\n\n\
             event: log\ndata: {\"line\":\"#2 npm ci token=***\"}\n\n\
             event: end\ndata: {\"status\":\"succeeded\",\"error\":null,\"rollout_id\":\"r1\"}\n\n",
        )],
    )
    .on(
        "GET",
        "/rollouts/r1",
        vec![Reply::json(
            200,
            &rollout(
                "succeeded",
                &[rollout_deployment("d1", "local", "succeeded", None)],
            ),
        )],
    )
    .on(
        "GET",
        "/deployments/d1/events",
        vec![Reply::json(200, &json!([event("succeeded", "live")]))],
    );
    let url = mock.start().await;

    let out = run(&url, &["deploy", "shop/api", "--from-git", "-f"]).await;
    let text = out.ok();
    assert!(
        text.contains("Build b1 of shop/api (0123456789ab feat: ship it):"),
        "{text}"
    );
    assert!(text.contains("#2 npm ci token=***"), "{text}");
    assert!(text.contains("Rollout r1:"), "{text}");
    assert!(text.contains("Deployment d1 on local succeeded"), "{text}");
}

#[tokio::test]
async fn builds_list_show_and_logs() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api/builds",
        vec![Reply::json(200, &json!([build("b2", "building", None, None)]))],
    )
    .on(
        "GET",
        "/builds",
        vec![Reply::json(200, &json!([]))],
    )
    .on(
        "GET",
        "/builds/b1",
        vec![Reply::json(200, &build("b1", "failed", None, Some("exit code 2")))],
    )
    .on(
        "GET",
        "/builds/b1/logs",
        vec![Reply::sse(
            "event: log\ndata: {\"line\":\"#3 ERROR: exit code: 2\"}\n\n\
             event: end\ndata: {\"status\":\"failed\",\"error\":\"exit code 2\",\"rollout_id\":null}\n\n",
        )],
    );
    let url = mock.start().await;

    let text = run(&url, &["builds", "ls", "shop/api", "--limit", "5"])
        .await
        .ok()
        .to_owned();
    let row = text.lines().nth(1).unwrap();
    assert!(
        row.contains("b2")
            && row.contains("building")
            && row.contains("0123456789ab")
            && row.contains("feat: ship it")
            && row.contains("Ada"),
        "{text}"
    );
    assert_eq!(
        mock.requests_to("GET", "/projects/shop/services/api/builds")[0].query,
        "limit=5"
    );
    assert_eq!(run(&url, &["builds", "list"]).await.ok(), "No builds.\n");

    let text = run(&url, &["builds", "show", "b1"]).await.ok().to_owned();
    assert!(
        text.contains("exit code 2") && text.contains("30s"),
        "{text}"
    );
    assert!(text.contains("zefir-build/shop/api:0123456789ab"), "{text}");

    let logs = run(&url, &["builds", "logs", "b1"]).await;
    assert_eq!(logs.out, "#3 ERROR: exit code: 2\n");
    assert_eq!(logs.failure(), "build b1 failed: exit code 2");
}

#[tokio::test]
async fn services_show_prints_the_github_source_and_last_build() {
    let mut api = service("s1", "api", "zefir-build/shop/api:0123456789ab");
    api["source"] = json!({ "type": "github", "repository": "acme/api", "branch": "main",
        "dockerfile": "Dockerfile", "context": ".", "auto_deploy": true });
    api["last_build"] = build("b1", "succeeded", Some("r1"), None);
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/api",
        vec![Reply::json(200, &api)],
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
    let text = run(&url, &["services", "show", "shop/api"])
        .await
        .ok()
        .to_owned();
    assert!(text.contains("github acme/api@main (Dockerfile)"), "{text}");
    assert!(
        text.contains("succeeded 0123456789ab feat: ship it (Ada,"),
        "{text}"
    );
}

// --- Backups ---------------------------------------------------------------------

fn backup(id: &str, overrides: &Value) -> Value {
    let mut backup = json!({
        "id": id, "kind": "manual", "policy_id": "p1", "project": "shop", "service": "db",
        "service_id": "s1", "node": "edge-1", "engine": "postgres", "database": "app",
        "destination": "local", "destination_name": null, "key": "k", "status": "succeeded",
        "phase": null, "size": 2048, "sha256": "ab", "error": null, "source_id": null,
        "requested_by": "admin", "restorable": true, "created_at": 0, "started_at": 0,
        "finished_at": 5000, "deleting": false, "delete_error": null
    });
    for (key, value) in overrides.as_object().unwrap() {
        backup[key] = value.clone();
    }
    backup
}

fn backup_policy(id: &str) -> Value {
    json!({ "id": id, "service_id": "s1", "engine": "postgres", "database": "app",
            "username": "app", "password_key": "POSTGRES_PASSWORD", "destination": "d1",
            "schedule": "daily 03:00", "keep": 7, "next_run_at": 1_767_225_600_000_i64,
            "created_at": 0, "updated_at": 0 })
}

fn backup_destination() -> Value {
    json!({ "id": "d1", "name": "offsite", "endpoint": "https://s3.example.com",
            "region": "auto", "bucket": "dumps", "prefix": null, "access_key_id": "AK",
            "addressing": "path", "created_at": 0, "updated_at": 0 })
}

#[tokio::test]
async fn backups_list_shows_where_each_one_is_and_why_it_failed() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/backups",
        vec![
            Reply::json(
                200,
                &json!([
                    backup("b1", &json!({})),
                    backup(
                        "b2",
                        &json!({ "destination": "d1", "destination_name": "offsite",
                                          "database": null })
                    ),
                    backup(
                        "b3",
                        &json!({ "status": "failed", "size": null,
                                          "error": "no space left on device" })
                    ),
                    backup("b4", &json!({ "status": "running", "phase": "dumping" })),
                    backup(
                        "b5",
                        &json!({ "deleting": true, "delete_error": "access denied" })
                    ),
                ]),
            ),
            Reply::json(200, &json!([])),
        ],
    );
    let url = mock.start().await;

    let out = run(&url, &["backups", "list", "shop/db", "-n", "5"]).await;
    let lines: Vec<&str> = out.ok().lines().collect();
    assert!(lines[1].contains("disk of edge-1") && lines[1].contains("2.0 KiB"));
    assert!(lines[2].contains("offsite") && lines[2].contains("(all)"));
    assert!(lines[3].contains("failed") && lines[3].contains("no space left on device"));
    assert!(lines[4].contains("running (dumping)"));
    assert!(lines[5].contains("deleting") && lines[5].contains("access denied"));
    let query = &mock.requests_to("GET", "/backups")[0].query;
    for part in ["limit=5", "project=shop", "service=db"] {
        assert!(query.contains(part), "{query}");
    }

    assert!(
        run(&url, &["backups", "ls"])
            .await
            .ok()
            .contains("No backups")
    );
}

#[tokio::test]
async fn a_backup_run_uses_the_only_policy_and_follows_it() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/db/backup-policies",
        vec![Reply::json(200, &json!([backup_policy("p1")]))],
    )
    .on(
        "POST",
        "/backup-policies/p1/run",
        vec![Reply::json(
            202,
            &json!([backup("b1", &json!({ "status": "queued" }))]),
        )],
    )
    .on(
        "GET",
        "/backups/b1",
        vec![
            Reply::json(
                200,
                &backup("b1", &json!({ "status": "running", "phase": "dumping" })),
            ),
            Reply::json(200, &backup("b1", &json!({}))),
            Reply::json(
                200,
                &backup(
                    "b1",
                    &json!({ "status": "failed", "error": "bad password" }),
                ),
            ),
        ],
    );
    let url = mock.start().await;
    let args = [
        "backups",
        "run",
        "shop/db",
        "--follow",
        "--poll-interval",
        "1ms",
    ];

    let out = run(&url, &args).await;
    assert_eq!(
        out.ok(),
        "Backup b1: running (dumping)\nBackup b1 succeeded in 5s (2.0 KiB).\n"
    );
    let failed = run(&url, &args).await;
    assert_eq!(
        failed.result.unwrap_err().to_string(),
        "backup b1 failed: bad password"
    );
}

#[tokio::test]
async fn a_backup_run_asks_which_policy_when_there_are_several_or_none() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/db/backup-policies",
        vec![
            Reply::json(200, &json!([backup_policy("p1"), backup_policy("p2")])),
            Reply::json(200, &json!([])),
        ],
    );
    let url = mock.start().await;
    for expected in ["choose one with --policy", "has no backup policy"] {
        let error = run(&url, &["backups", "run", "shop/db"]).await.result;
        let error = error.unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[tokio::test]
async fn a_restore_needs_the_name_of_its_target() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/backups/b1",
        vec![Reply::json(200, &backup("b1", &json!({})))],
    )
    .on(
        "POST",
        "/backups/b1/restore",
        vec![Reply::json(
            202,
            &backup("r1", &json!({ "kind": "restore", "status": "queued" })),
        )],
    );
    let url = mock.start().await;

    // The backup's own service is not the confirmation of another target.
    let args = [
        "backups",
        "restore",
        "b1",
        "--into",
        "shop/copy",
        "--confirm",
    ];
    let wrong = run(&url, &[&args[..], &["shop/db"]].concat()).await;
    let error = wrong.result.unwrap_err().to_string();
    assert!(error.contains("nothing was restored"), "{error}");
    assert!(mock.requests_to("POST", "/backups/b1/restore").is_empty());

    let out = run(&url, &[&args[..], &["shop/copy"]].concat()).await;
    assert!(out.ok().contains("Restore r1 into shop/copy started"));
    let own = [
        "backups",
        "restore",
        "b1",
        "--confirm",
        "shop/db",
        "--no-safety-backup",
    ];
    run(&url, &own).await.ok();
    let sent = mock.requests_to("POST", "/backups/b1/restore");
    assert_eq!(
        sent[0].json(),
        json!({ "target": "shop/copy", "confirm": "shop/copy", "safety_backup": true })
    );
    assert_eq!(
        sent[1].json(),
        json!({ "target": "shop/db", "confirm": "shop/db", "safety_backup": false })
    );
}

#[tokio::test]
async fn deleting_a_backup_says_when_its_file_is_still_there() {
    let mock = Mock::new();
    mock.on(
        "DELETE",
        "/backups/b1",
        vec![
            Reply::json(
                202,
                &backup(
                    "b1",
                    &json!({ "deleting": true, "delete_error": "edge-1 is offline" }),
                ),
            ),
            Reply::no_content(),
            Reply::no_content(),
        ],
    );
    let url = mock.start().await;
    let pending = run(&url, &["backups", "delete", "b1"]).await;
    assert!(
        pending
            .ok()
            .contains("could not be deleted yet: edge-1 is offline")
    );
    let deleted = run(&url, &["backups", "rm", "b1"]).await;
    assert_eq!(deleted.ok(), "Deleted backup b1.\n");
    let forgotten = run(&url, &["backups", "delete", "b1", "--forget"]).await;
    assert!(forgotten.ok().starts_with("Forgot backup b1."));
    let queries: Vec<String> = mock
        .requests_to("DELETE", "/backups/b1")
        .into_iter()
        .map(|r| r.query)
        .collect();
    assert_eq!(queries, ["forget=false", "forget=false", "forget=true"]);
}

#[tokio::test]
async fn a_policy_takes_what_is_missing_from_the_suggestion() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/db/backup-suggestion",
        vec![Reply::json(
            200,
            &json!({ "engine": "postgres", "database": "app", "username": "app",
                     "password_key": "POSTGRES_PASSWORD" }),
        )],
    )
    .on(
        "GET",
        "/backup-destinations",
        vec![Reply::json(200, &json!([backup_destination()]))],
    )
    .on(
        "POST",
        "/projects/shop/services/db/backup-policies",
        vec![Reply::json(201, &backup_policy("p1"))],
    );
    let url = mock.start().await;
    let add = ["backups", "policies", "add", "shop/db"];

    let out = run(
        &url,
        &[
            &add[..],
            &["--database", "other", "--destination", "offsite"],
        ]
        .concat(),
    )
    .await;
    assert!(out.ok().contains("password from POSTGRES_PASSWORD"));
    assert_eq!(
        mock.requests_to("POST", "/projects/shop/services/db/backup-policies")[0].json(),
        json!({ "engine": "postgres", "database": "other", "username": "app",
                "password_key": "POSTGRES_PASSWORD", "destination": "d1",
                "schedule": "daily 03:00", "keep": 7 })
    );

    // A suggestion for another engine is not used, nor an unknown destination.
    for (extra, expected) in [
        (["--engine", "mysql"], "pass --database"),
        (["--destination", "nowhere"], "no backup destination"),
    ] {
        let error = run(&url, &[&add[..], &extra].concat()).await.result;
        let error = error.unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(
        mock.requests_to("POST", "/projects/shop/services/db/backup-policies")
            .len(),
        1
    );
}

#[tokio::test]
async fn policies_and_destinations_are_listed_and_removed_by_name() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/projects/shop/services/db/backup-policies",
        vec![Reply::json(200, &json!([backup_policy("p1")]))],
    )
    .on(
        "GET",
        "/backup-destinations",
        vec![Reply::json(200, &json!([backup_destination()]))],
    )
    .on("DELETE", "/backup-policies/p1", vec![Reply::no_content()])
    .on(
        "DELETE",
        "/backup-destinations/d1",
        vec![Reply::no_content()],
    );
    let url = mock.start().await;

    let policies = run(&url, &["backups", "policies", "list", "shop/db"]).await;
    let policies = policies.ok();
    assert!(policies.contains("offsite") && policies.contains("2026-01-01"));
    let removed = run(&url, &["backups", "policies", "rm", "p1"]).await;
    assert!(removed.ok().contains("Its backups stay"));
    let listed = run(&url, &["backups", "destinations", "list"]).await;
    assert!(listed.ok().contains("https://s3.example.com"));
    let removed = run(&url, &["backups", "destinations", "rm", "offsite"]).await;
    assert_eq!(removed.ok(), "Removed destination offsite.\n");
}

#[test]
fn the_secret_key_of_a_destination_is_not_an_argument() {
    let err = Cli::try_parse_from([
        "zefir",
        "backups",
        "destinations",
        "add",
        "offsite",
        "--endpoint",
        "https://s3.example.com",
        "--bucket",
        "b",
        "--access-key-id",
        "AK",
        "--secret-access-key",
        "x",
    ])
    .unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
}

fn compose_preview(digest: Option<&str>) -> Value {
    json!({
        "project": "shop", "digest": digest, "conflicts": [], "hidden_findings": 0,
        "findings": [{ "level": "note", "code": "order-inferred", "service": "web", "line": 2,
                       "params": {}, "message": "deployed after `db`\u{1b}[31m" }],
        "services": [{
            "name": "web", "image": "acme/web:1", "port": 3000, "domains": ["shop.example"],
            "depends_on": ["db"],
            "variables": [
                { "name": "DB_PASS", "secret": true, "value": null },
                { "name": "LEVEL", "secret": false, "value": "info" }
            ],
            "volumes": [{ "source": "shop--data", "target": "/data", "read_only": false }]
        }],
        "deploy_order": [["db"], ["web"]],
        "env_files": [{ "path": "./web.env", "required": true, "supplied": false }]
    })
}

#[tokio::test]
async fn compose_import_sends_what_was_previewed_and_follows() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("compose.yml");
    std::fs::write(&file, "services: {}\n").unwrap();
    std::fs::write(dir.path().join(".env"), "DB_PASS=hunter2\n").unwrap();
    std::fs::write(dir.path().join("web.env"), "LEVEL=info\n").unwrap();
    let mock = Mock::new();
    mock.on(
        "POST",
        "/compose/preview",
        vec![Reply::json(200, &compose_preview(Some("d1g3st")))],
    )
    .on(
        "POST",
        "/compose/import",
        vec![Reply::json(
            201,
            &json!({
                "project": { "name": "shop", "display_name": "Shop", "created_at": 0 },
                "services": [service("s1", "web", "acme/web:1")],
                "deploy_order": [["web"]]
            }),
        )],
    )
    .on(
        "GET",
        "/projects/shop/services/web/deployments",
        vec![Reply::json(
            200,
            &json!([deployment("d1", "succeeded", true, None)]),
        )],
    );
    let url = mock.start().await;
    let out = run(
        &url,
        &[
            "compose",
            "import",
            file.to_str().unwrap(),
            "shop",
            "--name",
            "Shop",
            "--domain",
            "web=shop.example",
            "--domain",
            "web=shop.example/api",
            "--port",
            "web=3000",
            "--probe-port",
            "db=0",
            "--secret",
            "web/A",
            "--plain",
            "web/B",
            "--empty-volume",
            "./media",
            "--allow-host-path",
            "/srv/media",
            "--with-profile",
            "dev",
            "--node",
            "edge-1",
            "--yes",
            "--follow",
            "--poll-interval",
            "1ms",
        ],
    )
    .await;
    let text = out.ok();
    for expected in [
        "deployed after `db`\u{fffd}[31m",
        "(secret)",
        "shop--data",
        "Deployed in this order: db → web.",
        "Every service of shop is deployed.",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(out.err.contains("Variables read from: .env, ./web.env"));
    assert!(!format!("{text}{}", out.err).contains("hunter2"));

    let previews = mock.requests_to("POST", "/compose/preview");
    assert_eq!(previews.len(), 2, "again once the env files are known");
    let mut expected = json!({
        "project": "shop", "display_name": "Shop", "node": "edge-1",
        "file": "services: {}\n", "env": "DB_PASS=hunter2\n",
        "env_files": { "./web.env": "LEVEL=info\n" },
        "profiles": ["dev"], "empty_volumes": ["./media"], "host_paths": ["/srv/media"],
        "services": {
            "web": { "domains": ["shop.example", "shop.example/api"], "port": 3000,
                     "secrets": { "A": true, "B": false } },
            "db": { "probe_port": 0 }
        }
    });
    let sent: Value = serde_json::from_str(&previews[1].body).unwrap();
    assert_eq!(sent, expected);
    let import = &mock.requests_to("POST", "/compose/import")[0];
    expected["digest"] = json!("d1g3st");
    let sent: Value = serde_json::from_str(&import.body).unwrap();
    assert_eq!(sent, expected);
}

#[tokio::test]
async fn compose_never_imports_a_file_with_problems() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("compose.yml");
    std::fs::write(&file, "services: {}\n").unwrap();
    let mut preview = compose_preview(None);
    preview["findings"][0]["level"] = json!("blocker");
    preview["conflicts"] = json!(["project `shop` already exists"]);
    preview["env_files"] = json!([]);
    let mock = Mock::new();
    mock.on("POST", "/compose/preview", vec![Reply::json(200, &preview)]);
    let url = mock.start().await;
    let file = file.to_str().unwrap();
    for args in [
        &["compose", "import", file, "shop", "--yes"][..],
        &["compose", "preview", file, "--project", "shop"],
        &["--json", "compose", "preview", file, "--project", "shop"],
    ] {
        let out = run(&url, args).await;
        assert!(out.failure().contains("2 problem(s)"), "{}", out.failure());
        assert!(out.out.contains("already exists"), "{}", out.out);
    }
    assert!(mock.requests_to("POST", "/compose/import").is_empty());

    for wrong in [
        ["--domain", "shop.example"],
        ["--port", "web=many"],
        ["--secret", "KEY"],
        ["--env-file", "x"],
    ] {
        let out = run(&url, &["compose", "preview", file, wrong[0], wrong[1]]).await;
        assert!(out.failure().contains(wrong[0]), "{}", out.failure());
    }
}
