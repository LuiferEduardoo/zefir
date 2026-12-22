//! The first-run setup token file, `<data_dir>/setup-token`: the real
//! `zefir-control serve` (no agent) against a temporary data directory.
//! Written `0600` while no user exists and never logged, replaced at every
//! start, removed by the first user (setup or `user create`) and at a start
//! with a user.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

const PASSWORD: &str = "correct horse battery staple";

struct Server {
    dir: TempDir,
    port: u16,
}

impl Server {
    /// A data directory, a master key and a configuration on a free port.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let key = dir.path().join("master.key");
        let keygen = Self::command()
            .args(["keygen", "--out"])
            .arg(&key)
            .output()
            .unwrap();
        assert!(keygen.status.success(), "{keygen:?}");
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config = format!(
            "listen = \"127.0.0.1:{port}\"\ndata_dir = \"{}\"\nmaster_key_file = \"{}\"\n",
            dir.path().display(),
            key.display()
        );
        std::fs::write(dir.path().join("zefir.toml"), config).unwrap();
        Self { dir, port }
    }

    /// `zefir-control` with no `ZEFIR_*` variable from the environment.
    fn command() -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zefir-control"));
        for (key, _) in std::env::vars() {
            if key.starts_with("ZEFIR_") {
                command.env_remove(key);
            }
        }
        command.env("ZEFIR_LOG", "info");
        command
    }

    fn token_file(&self) -> PathBuf {
        self.dir.path().join("setup-token")
    }

    fn start(&self) -> Child {
        Self::command()
            .arg("--config")
            .arg(self.dir.path().join("zefir.toml"))
            .arg("serve")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Stops `child` and returns everything it logged.
    fn stop(child: Child) -> String {
        let mut child = child;
        child.kill().unwrap();
        let output = child.wait_with_output().unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    /// Waits until the API answers.
    fn wait_ready(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("zefir-control did not start");
    }

    fn post_json(&self, path: &str, body: &str) -> u16 {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response[9..12].parse().unwrap()
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn read_token(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().trim_end().to_owned()
}

#[test]
fn the_setup_token_lives_in_a_private_file_until_the_first_user() {
    let server = Server::new();
    let file = server.token_file();

    // First start: the token is in the file, not in the log.
    let child = server.start();
    server.wait_ready();
    let first = read_token(&file);
    assert_eq!(first.len(), 43, "256 bits, base64url: {first:?}");
    assert_eq!(mode(&file), 0o600);
    let log = Server::stop(child);
    assert!(!log.contains(&first), "the token was logged:\n{log}");
    assert!(log.contains(&file.display().to_string()), "{log}");

    // A restart replaces it; the old one is useless.
    let child = server.start();
    server.wait_ready();
    let second = read_token(&file);
    assert_ne!(first, second);
    let stale =
        format!(r#"{{"setup_token":"{first}","username":"admin","password":"{PASSWORD}"}}"#);
    assert_eq!(server.post_json("/api/v1/auth/setup", &stale), 401);
    assert!(file.exists());

    // The first user is created with it: the file is removed.
    let setup =
        format!(r#"{{"setup_token":"{second}","username":"admin","password":"{PASSWORD}"}}"#);
    assert_eq!(server.post_json("/api/v1/auth/setup", &setup), 201);
    assert!(!file.exists(), "the setup token file outlived the setup");
    let log = Server::stop(child);
    assert!(!log.contains(&second), "the token was logged:\n{log}");

    // A start with a user removes a leftover file and writes none.
    std::fs::write(&file, "leftover\n").unwrap();
    let child = server.start();
    server.wait_ready();
    Server::stop(child);
    assert!(
        !file.exists(),
        "a leftover token survived a start with a user"
    );
}

#[test]
fn user_create_removes_the_token_of_a_running_server() {
    let server = Server::new();
    let file = server.token_file();
    let child = server.start();
    server.wait_ready();
    assert!(file.exists());

    let mut create = Server::command()
        .arg("--config")
        .arg(server.dir.path().join("zefir.toml"))
        .args(["user", "create", "--username", "admin", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(create.stdin.take().unwrap(), "{PASSWORD}").unwrap();
    let output = create.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!file.exists());
    Server::stop(child);
}
