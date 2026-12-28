use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use zeroize::Zeroizing;

use super::test_yaml::read;
use super::*;
use crate::{DeployStrategy, ProjectName};

/// A plan request, from the least that is needed.
#[derive(Default)]
struct Case {
    file: String,
    dotenv: String,
    env_files: BTreeMap<String, Zeroizing<String>>,
    choices: Choices,
}

impl Case {
    fn new(file: &str) -> Self {
        Self {
            file: file.to_owned(),
            ..Self::default()
        }
    }

    fn dotenv(mut self, text: &str) -> Self {
        text.clone_into(&mut self.dotenv);
        self
    }

    fn env_file(mut self, path: &str, text: &str) -> Self {
        self.env_files
            .insert(path.to_owned(), Zeroizing::new(text.to_owned()));
        self
    }

    fn choose(mut self, change: impl FnOnce(&mut Choices)) -> Self {
        change(&mut self.choices);
        self
    }

    fn service(self, name: &str, change: impl FnOnce(&mut ServiceChoices)) -> Self {
        self.choose(|c| change(c.services.entry(name.to_owned()).or_default()))
    }

    fn plan(&self) -> ComposePlan {
        plan(&Import {
            project: &ProjectName::new("shop").unwrap(),
            file: &read(&self.file),
            dotenv: &self.dotenv,
            env_files: &self.env_files,
            choices: &self.choices,
        })
    }
}

/// The findings of one level as `service:line code`.
fn found(plan: &ComposePlan, level: Level) -> Vec<String> {
    plan.findings
        .iter()
        .filter(|f| f.level == level)
        .map(|f| {
            format!(
                "{}:{} {}",
                f.service.as_deref().unwrap_or("-"),
                f.line.map_or("-".to_owned(), |l| l.to_string()),
                f.code.as_str()
            )
        })
        .collect()
}

fn blockers(plan: &ComposePlan) -> Vec<String> {
    found(plan, Level::Blocker)
}

fn has(plan: &ComposePlan, code: Code) -> bool {
    plan.findings.iter().any(|f| f.code == code)
}

fn service<'p>(plan: &'p ComposePlan, name: &str) -> &'p PlannedService {
    plan.services.iter().find(|s| s.name == name).unwrap()
}

fn one(body: &str) -> String {
    format!("services:\n  web:\n    image: nginx\n    restart: always\n{body}")
}

#[test]
fn a_web_application_with_its_database() {
    let plan = Case::new(
        "\
name: My Shop
services:
  web:
    image: ghcr.io/acme/web:${TAG:-1.2}
    restart: unless-stopped
    ports: [\"8080:3000\"]
    environment:
      DATABASE_URL: postgres://app:${DB_PASS}@db:5432/app
      LOG_LEVEL: info
    stop_grace_period: 1m
    volumes: [\"uploads:/uploads:ro\"]
  db:
    image: postgres:18
    restart: always
    environment: [\"POSTGRES_PASSWORD=${DB_PASS}\", \"POSTGRES_USER=app\"]
    volumes: [\"data:/var/lib/postgresql\"]
volumes:
  data:
  uploads: {}
"
        .replace("{}\n", "\n")
        .as_str(),
    )
    .dotenv("DB_PASS=hunter2\n")
    .service("web", |web| web.domains = vec!["shop.example/app".into()])
    .plan();
    assert_eq!(blockers(&plan), [] as [&str; 0]);
    assert_eq!(plan.suggested_name.as_deref(), Some("my-shop"));
    assert_eq!(plan.levels, [["db"], ["web"]]);

    let web = service(&plan, "web");
    assert_eq!(web.image.as_ref().unwrap().as_str(), "ghcr.io/acme/web:1.2");
    assert_eq!((web.port, web.probe_port), (Some(3000), None));
    assert_eq!(web.domains.first().unwrap().to_string(), "shop.example/app");
    assert_eq!(web.stop_grace_secs, Some(60));
    assert_eq!(web.strategy, DeployStrategy::BlueGreen);
    assert_eq!(web.volumes[0].to_string(), "shop--uploads:/uploads:ro");
    let url = &web.variables["DATABASE_URL"];
    assert_eq!(url.value.as_str(), "postgres://app:hunter2@db:5432/app");
    assert!(url.secret);
    assert!(!web.variables["LOG_LEVEL"].secret);
    assert_eq!(web.inferred, BTreeSet::from(["db".to_owned()]));

    let db = service(&plan, "db");
    assert_eq!(db.probe_port, Some(5432));
    assert_eq!(db.strategy, DeployStrategy::StopFirst);
    assert!(db.variables["POSTGRES_PASSWORD"].secret);
}

#[test]
fn every_refused_key_blocks_and_every_ignored_one_warns() {
    for (key, decision) in SERVICE_KEYS {
        let plan = Case::new(&one(&format!("    {key}: something\n"))).plan();
        let expected = match decision {
            Decision::Handled => continue,
            Decision::Refused(reason) => (Level::Blocker, Code::RefusedKey, reason),
            Decision::Ignored(reason) => (Level::Warning, Code::IgnoredKey, reason),
        };
        let finding = plan
            .findings
            .iter()
            .find(|f| f.params.get("key").is_some_and(|k| k == key))
            .unwrap_or_else(|| panic!("nothing about {key}"));
        assert_eq!((finding.level, finding.code), (expected.0, expected.1));
        assert_eq!(finding.params["reason"], expected.2.as_str(), "{key}");
        assert_eq!(
            (finding.service.as_deref(), finding.line),
            (Some("web"), Some(5))
        );
    }
    for (key, decision) in TOP_LEVEL_KEYS {
        let plan = Case::new(&format!("{}{key}:\n  a: b\n", one(""))).plan();
        let refused = matches!(decision, Decision::Refused(_));
        assert_eq!(has(&plan, Code::RefusedKey), refused, "{key}");
    }
}

#[test]
fn unknown_keys_block_and_extensions_are_skipped() {
    let plan = Case::new(&one(
        "    imagen: x\n    x-note: y\nx-common:\n  a: b\nfoo: 1\n",
    ))
    .plan();
    assert_eq!(blockers(&plan), ["-:9 unknown-key", "web:5 unknown-key"]);
    for (body, key) in [
        ("    deploy:\n      foo: 1\n", "deploy.foo"),
        (
            "    depends_on:\n      web:\n        foo: 1\n",
            "depends_on.foo",
        ),
        (
            "    ports:\n      - target: 80\n        foo: 1\n",
            "ports.foo",
        ),
        (
            "    env_file:\n      - path: a\n        foo: 1\n",
            "env_file.foo",
        ),
        (
            "    networks:\n      default:\n        foo: 1\n",
            "networks.foo",
        ),
        (
            "    volumes:\n      - type: tmpfs\n        target: /x\n        foo: 1\n",
            "volumes.foo",
        ),
    ] {
        let plan = Case::new(&one(body)).plan();
        let unknown: Vec<_> = plan
            .findings
            .iter()
            .filter(|f| f.code == Code::UnknownKey)
            .map(|f| f.params["key"].as_str())
            .collect();
        assert_eq!(unknown, [key]);
    }
}

#[test]
fn values_of_the_wrong_form_block() {
    for body in [
        "    environment: text\n",
        "    environment:\n      A: [1, 2]\n",
        "    environment:\n      - [1, 2]\n",
        "    command:\n      a: b\n",
        "    command: [0755]\n",
        "    command: [true, 0755]\n",
        "    ports: 80\n",
        "    ports:\n      - published: 80\n",
        "    ports: [web]\n",
        "    volumes: text\n",
        "    volumes: [\"a:/b:ro:x\"]\n",
        "    volumes:\n      - target: /x\n",
        "    depends_on:\n      web:\n        condition: maybe\n",
        "    stop_grace_period: 10\n",
        "    deploy: text\n",
        "    env_file:\n      - required: false\n",
        "    env_file:\n      - path: a\n        format: json\n",
    ] {
        assert!(Case::new(&one(body)).plan().is_blocked(), "{body}");
    }
    for file in [
        "services:\n",
        "services: text\n",
        "a: b\n",
        "services:\n  web:\n",
    ] {
        assert!(Case::new(file).plan().is_blocked(), "{file}");
    }
}

#[test]
fn variables_come_from_dotenv_only() {
    let file = one("    environment:\n      A: ${HOME}\n      B: $COMPOSE_PROJECT_NAME\n");
    let plan = Case::new(&file).plan();
    assert_eq!(blockers(&plan), ["web:6 variable-unset"]);
    let plan = Case::new(&file)
        .dotenv("HOME=x\nCOMPOSE_PROJECT_NAME=other\n")
        .plan();
    assert_eq!(service(&plan, "web").variables["A"].value.as_str(), "x");
    assert_eq!(service(&plan, "web").variables["B"].value.as_str(), "shop");
    // A key that is not used needs no variable.
    let plan = Case::new(&one(
        "    logging: ${NOPE}\n    healthcheck:\n      test: ${NOPE}\n",
    ))
    .plan();
    assert!(!plan.is_blocked());
    // The error of `.env` has the line of `.env`.
    let plan = Case::new(&one("")).dotenv("A=1\nB=$X\n").plan();
    assert_eq!(
        blockers(&plan),
        ["-:- env-file-invalid", "-:- variable-unset"]
    );
    assert_eq!(plan.findings[0].params["at"], "2");
}

#[test]
fn environment_wins_over_env_files_and_later_files_over_earlier() {
    let file = one("    env_file:
      - a.env
      - path: ./b.env
        required: false
      - path: gone.env
        required: false
      - path: raw.env
        format: raw
    environment:
      C: last
      FROM_DOTENV:
      NOWHERE:
");
    let case = Case::new(&file)
        .dotenv("FROM_DOTENV=yes\n")
        .env_file("./a.env", "A=1\nB=1\nC=1\n")
        .env_file("b.env", "B=2\nC=2\n")
        .env_file("raw.env", "R='$x'\n");
    let plan = case.plan();
    assert_eq!(blockers(&plan), [] as [&str; 0]);
    let values: Vec<String> = service(&plan, "web")
        .variables
        .iter()
        .map(|(k, v)| format!("{k}={}", v.value.as_str()))
        .collect();
    assert_eq!(
        values,
        ["A=1", "B=2", "C=last", "FROM_DOTENV=yes", "R='$x'"]
    );
    assert!(has(&plan, Code::EnvFileSkipped));
    assert!(has(&plan, Code::VariableDropped));
    let files: Vec<_> = plan
        .env_files
        .iter()
        .map(|f| (f.path.as_str(), f.required, f.supplied))
        .collect();
    assert_eq!(
        files,
        [
            ("a.env", true, true),
            ("./b.env", false, true),
            ("gone.env", false, false),
            ("raw.env", true, true)
        ]
    );

    let plan = Case::new(&one("    env_file: ./a.env\n")).plan();
    assert_eq!(blockers(&plan), ["web:5 env-file-missing"]);
    let plan = Case::new(&one("")).env_file("typo.env", "A=1").plan();
    assert_eq!(blockers(&plan), ["-:- choice-unknown"]);
}

#[test]
fn values_yaml_would_change_need_quotes() {
    let plan = Case::new(&one(
        "    environment:\n      A: 0755\n      B: \"0755\"\n      C: 8080\n      D: yes\n      E: true\n      a.b: x\n",
    ))
    .plan();
    assert_eq!(
        blockers(&plan),
        ["web:6 variable-ambiguous", "web:11 variable-name"]
    );
    let variables = &service(&plan, "web").variables;
    assert_eq!(variables["D"].value.as_str(), "yes");
    assert_eq!(variables["E"].value.as_str(), "true");
}

#[test]
fn credentials_stay_in_variables() {
    let dotenv = "DB_PASS=hunter2\n";
    for body in [
        "    command: app --db $DB_PASS\n",
        "    command: [app, \"$DB_PASS\"]\n",
        "    container_name: $DB_PASS\n",
        "    volumes: [\"./$DB_PASS:/x\"]\n",
        "    env_file: $DB_PASS\n",
        "    networks: [$DB_PASS]\n",
        "    ports: [\"$DB_PASS\"]\n",
        "    depends_on: [$DB_PASS]\n",
        "    profiles: [$DB_PASS]\n",
        "    stop_grace_period: $DB_PASS\n",
    ] {
        let plan = Case::new(&one(body)).dotenv(dotenv).plan();
        assert!(
            has(&plan, Code::SecretOutsideVariable) || has(&plan, Code::SecretInCommand),
            "{body}"
        );
        assert!(
            !format!("{:?}", plan.findings).contains("hunter2"),
            "{body}"
        );
        assert!(plan.services.iter().all(|s| s.command.is_none()), "{body}");
    }
    let plan = Case::new("services:\n  web:\n    image: x:$DB_PASS\n")
        .dotenv(dotenv)
        .plan();
    assert_eq!(blockers(&plan), ["web:3 secret-outside-variable"]);
    // Expanded by a shell in the container, it never leaves the variable.
    let plan = Case::new(&one(
        "    command: [sh, -c, 'exec app --password \"$$DB_PASS\"']\n    environment:\n      DB_PASS: $DB_PASS\n",
    ))
    .dotenv(dotenv)
    .plan();
    assert_eq!(blockers(&plan), [] as [&str; 0]);
    assert!(!has(&plan, Code::CommandLiteralSecret));
    assert_eq!(
        service(&plan, "web").command.as_ref().unwrap()[2],
        "exec app --password \"$DB_PASS\""
    );
}

#[test]
fn a_literal_credential_in_the_command_is_a_warning() {
    for (command, warns) in [
        ("app --password=hunter2", true),
        ("redis-server --requirepass hunter2", true),
        ("app --token abc", true),
        ("app postgres://u:p@db/x", true),
        ("app --port 80 --log-level info", false),
        ("app --password-file /run/x", false),
    ] {
        let plan = Case::new(&one(&format!("    command: {command}\n"))).plan();
        assert_eq!(has(&plan, Code::CommandLiteralSecret), warns, "{command}");
        assert_eq!(service(&plan, "web").command_sensitive, warns);
        assert!(!plan.is_blocked());
    }
    let plan = Case::new(&one("    command: a && b\n")).plan();
    assert_eq!(blockers(&plan), ["web:5 command-syntax"]);
    let plan = Case::new(&one("    command: []\n")).plan();
    assert_eq!(blockers(&plan), ["web:5 command-empty"]);
}

#[test]
fn the_user_decides_what_is_a_secret() {
    let file = one("    environment:\n      BANNER_KEY: hello\n      COLOR: red\n      URL: a$P\n");
    let case = Case::new(&file).dotenv("P=x\n");
    let plan = case.plan();
    let secrets = |plan: &ComposePlan| -> Vec<bool> {
        let variables = &service(plan, "web").variables;
        variables.values().map(|v| v.secret).collect()
    };
    assert_eq!(secrets(&plan), [true, false, false]);
    let plan = case
        .service("web", |web| {
            web.secrets = [("BANNER_KEY".into(), false), ("COLOR".into(), true)].into();
        })
        .plan();
    assert_eq!(secrets(&plan), [false, true, false]);
    assert!(has(&plan, Code::VariableMarkedPlain));
}

#[test]
fn what_a_chosen_secret_is_built_from_is_secret_everywhere() {
    let file = one("    environment:\n      BANNER: $TEXT\n    command: app --banner $TEXT\n");
    let case = Case::new(&file).dotenv("INNER=hunter2\nTEXT=$INNER\n");
    assert!(!case.plan().is_blocked());
    let case = case.service("web", |web| web.secrets = [("BANNER".into(), true)].into());
    assert_eq!(blockers(&case.plan()), ["web:7 secret-in-command"]);
    // Also through the variable it was built from in turn.
    let inner = Case {
        file: file.replace("--banner $TEXT", "--banner $INNER"),
        ..case
    };
    assert_eq!(blockers(&inner.plan()), ["web:7 secret-in-command"]);
}

#[test]
fn a_name_that_is_not_a_slug_is_suggested_another() {
    let plan = Case::new(
        "\
services:
  my_db:
    image: postgres
  my-db:
    image: postgres
  web:
    image: x
    depends_on: [my_db]
    environment:
      URL: postgres://my_db/my_db_x
      OTHER: my_db_x
",
    )
    .plan();
    let finding = &plan.findings[0];
    assert_eq!(finding.code, Code::ServiceName);
    assert_eq!(finding.params["suggestion"], "my-db-2");
    assert_eq!(finding.params["lines"], "2, 8, 10");
}

#[test]
fn names_zefir_does_not_resolve_warn_or_block() {
    let file = |url: &str| {
        format!(
            "\
services:
  web:
    image: x
    environment:
      URL: {url}
  db:
    image: postgres
    container_name: shop-db
    hostname: db
    networks:
      default:
        aliases: [database]
"
        )
    };
    let plan = Case::new(&file("http://other")).plan();
    assert_eq!(blockers(&plan), [] as [&str; 0]);
    let lost = plan.findings.iter().filter(|f| f.code == Code::NameLost);
    assert_eq!(lost.count(), 2);
    let plan = Case::new(&file("postgres://database/x")).plan();
    assert_eq!(blockers(&plan), ["db:12 name-lost-in-use"]);
    assert_eq!(plan.findings[0].params["user"], "web");

    let links = |link: &str| {
        Case::new(&format!(
            "services:\n  a:\n    image: x\n    links: [\"{link}\"]\n    command: ping cache\n  redis:\n    image: redis\n"
        ))
        .plan()
    };
    assert_eq!(
        blockers(&links("redis:cache")),
        ["redis:4 name-lost-in-use"]
    );
    assert_eq!(links("redis").levels, [["redis"], ["a"]]);
}

#[test]
fn host_paths_need_their_own_confirmation() {
    let file = one("    volumes:
      - /srv/media/:/media
      - /etc/localtime:/etc/localtime:ro
      - type: bind
        source: /srv/other
        target: /other
        read_only: true
");
    let plan = Case::new(&file).plan();
    assert_eq!(
        blockers(&plan),
        [
            "web:6 host-path-unconfirmed",
            "web:7 host-path-unconfirmed",
            "web:8 host-path-unconfirmed"
        ]
    );
    assert_eq!(service(&plan, "web").volumes, []);
    // A path is confirmed itself, not what is around it.
    let plan = Case::new(&file)
        .choose(|c| c.host_paths = ["/srv".into(), "/srv/media".into()].into())
        .plan();
    assert_eq!(blockers(&plan).len(), 3, "{:?}", blockers(&plan));
    let plan = Case::new(&file)
        .choose(|c| {
            c.host_paths = [
                "/srv/media".into(),
                "/etc/localtime".into(),
                "/srv/other".into(),
            ]
            .into();
        })
        .plan();
    assert_eq!(blockers(&plan), [] as [&str; 0]);
    let volumes: Vec<_> = service(&plan, "web")
        .volumes
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        volumes,
        [
            "/srv/media:/media",
            "/etc/localtime:/etc/localtime:ro",
            "/srv/other:/other:ro"
        ]
    );
}

#[test]
fn the_server_itself_is_never_mounted() {
    for (path, code) in [
        ("/var/run/docker.sock", Code::HostPathRefused),
        ("/run/docker.sock", Code::HostPathRefused),
        ("/", Code::HostPathRefused),
        ("/var", Code::HostPathRefused),
        ("/proc", Code::HostPathRefused),
        ("/var/lib/zefir", Code::HostPathRefused),
        ("/etc", Code::HostPathRefused),
        ("/usr/share", Code::HostPathReadOnly),
        ("/srv/../var/run/docker.sock", Code::HostPathInvalid),
        ("/srv//x", Code::HostPathInvalid),
    ] {
        let plan = Case::new(&one(&format!("    volumes: [\"{path}:/x\"]\n")))
            .choose(|c| c.host_paths = [path.to_owned()].into())
            .plan();
        assert!(has(&plan, code), "{path}: {:?}", blockers(&plan));
        assert_eq!(service(&plan, "web").volumes, []);
        assert!(plan.host_paths.is_empty());
    }
}

#[test]
fn relative_paths_can_become_empty_volumes() {
    let file = one(
        "    volumes:\n      - ./data:/data\n      - ./data/:/again:ro\n      - ./app.conf:/app.conf\n",
    );
    let plan = Case::new(&file).plan();
    assert_eq!(
        blockers(&plan),
        [
            "web:6 relative-path",
            "web:7 relative-file",
            "web:8 relative-file"
        ]
    );
    assert_eq!(plan.relative_paths, [("./data".to_owned(), false)].into());

    let plan = Case::new(&one("    volumes: [\"./data:/data\"]\n"))
        .choose(|c| c.empty_volumes = ["data".into()].into())
        .plan();
    assert_eq!(blockers(&plan), [] as [&str; 0]);
    let volume = &service(&plan, "web").volumes[0];
    assert!(volume.to_string().starts_with("shop--data-"), "{volume}");
}

#[test]
fn volumes_from_outside_the_project_are_refused() {
    let with = |options: &str| {
        Case::new(&format!(
            "{}volumes:\n  data:\n{options}",
            one("    volumes: [\"data:/data:z\"]\n")
        ))
        .plan()
    };
    for options in [
        "",
        "    driver: local\n",
        "    external: false\n",
        "    labels:\n      a: b\n",
    ] {
        assert_eq!(blockers(&with(options)), [] as [&str; 0], "{options}");
    }
    for options in [
        "    external: true\n",
        "    external: \"false\"\n",
        "    name: other\n",
        "    driver: nfs\n",
        "    driver_opts:\n      type: nfs\n",
    ] {
        assert_eq!(blockers(&with(options)), ["-:8 refused-key"], "{options}");
    }
    for (volume, code) in [
        ("nope:/x", Code::VolumeUndeclared),
        ("/x", Code::VolumeAnonymous),
        ("data:x", Code::VolumeTarget),
        ("data:/", Code::VolumeTarget),
        ("data:/x:rshared", Code::RefusedKey),
    ] {
        let body = one(&format!("    volumes: [\"{volume}\"]\nvolumes:\n  data:\n"));
        assert!(has(&Case::new(&body).plan(), code), "{volume}");
    }
}

#[test]
fn ports_are_offered_and_never_published() {
    let plan = Case::new(&one(
        "    ports: [\"80:8080\", \"53:53/udp\"]\n    expose: [9000]\n",
    ))
    .plan();
    let web = service(&plan, "web");
    assert_eq!(web.ports, [8080, 9000]);
    assert_eq!((web.port, web.probe_port), (Some(8080), Some(8080)));
    let finding = plan
        .findings
        .iter()
        .find(|f| f.code == Code::PortsNotPublished);
    assert_eq!(finding.unwrap().params["ports"], "8080/tcp, 53/udp");

    let two = Case::new(&one("    ports: [\"80:80\", \"443:443\"]\n"))
        .service("web", |web| web.domains = vec!["a.example".into()]);
    assert_eq!(blockers(&two.plan()), ["web:2 port-needed"]);
    let two = two.service("web", |web| web.port = Some(80));
    assert_eq!(service(&two.plan(), "web").port, Some(80));
    let bad = two.service("web", |web| {
        web.port = Some(0);
        web.domains = vec!["http://x".into()];
    });
    assert_eq!(
        blockers(&bad.plan()),
        ["web:2 port-invalid", "web:2 domain-invalid"]
    );
}

#[test]
fn probes_follow_the_image_and_the_choice() {
    let probe = |image: &str, choice: Option<u16>| {
        let plan = Case::new(&format!("services:\n  a:\n    image: {image}\n"))
            .service("a", |a| a.probe_port = choice)
            .plan();
        service(&plan, "a").probe_port
    };
    assert_eq!(probe("valkey/valkey:9", None), Some(6379));
    assert_eq!(probe("mariadb", None), Some(3306));
    assert_eq!(probe("worker", None), None);
    assert_eq!(probe("worker", Some(9000)), Some(9000));
    assert_eq!(probe("redis", Some(0)), None);
}

#[test]
fn a_database_image_is_probed_if_it_runs_the_server() {
    let probe = |command: &str| {
        let file = format!("services:\n  a:\n    image: postgres:18\n    command: {command}\n");
        service(&Case::new(&file).plan(), "a").probe_port
    };
    assert_eq!(probe("postgres -c shared_buffers=1GB"), Some(5432));
    assert_eq!(probe("-c shared_buffers=1GB"), Some(5432));
    let script = "[sh, -c, 'exec /usr/local/bin/docker-entrypoint.sh postgres']";
    assert_eq!(probe(script), Some(5432));
    assert_eq!(probe("[sh, -c, 'pg_dump app > /b/app.sql']"), None);
    assert_eq!(probe("psql postgres://db/app"), None);
}

#[test]
fn profiles_choose_services() {
    let file = "\
services:
  web:
    image: x
    depends_on:
      debug:
        condition: service_started
        required: false
  debug:
    image: y
    profiles: [dev, test]
";
    let plan = Case::new(file).plan();
    assert_eq!(plan.skipped, ["debug"]);
    assert_eq!(plan.services.len(), 1);
    assert!(!plan.is_blocked());
    let plan = Case::new(file)
        .choose(|c| c.profiles = ["dev".into()].into())
        .plan();
    assert_eq!(plan.levels, [["debug"], ["web"]]);
    let plan = Case::new(file)
        .choose(|c| c.profiles = ["prod".into()].into())
        .plan();
    assert_eq!(blockers(&plan), ["-:- choice-unknown"]);
    let plan = Case::new(&file.replace("false", "true")).plan();
    assert_eq!(blockers(&plan), ["web:5 depends-skipped"]);
}

#[test]
fn the_order_is_the_stated_one_and_then_the_inferred() {
    // As WordPress and Gitea publish them, without `depends_on`.
    let plan = Case::new(
        "\
services:
  wordpress:
    image: wordpress
    environment:
      WORDPRESS_DB_HOST: db
      WORDPRESS_DB_USER: wordpress
  db:
    image: mysql
    environment:
      MYSQL_USER: wordpress
",
    )
    .plan();
    assert_eq!(plan.levels, [["db"], ["wordpress"]]);

    let cycle = "\
services:
  a:
    image: x
    environment:
      PEER: http://b
    depends_on: [c]
  b:
    image: x
    environment:
      PEER: http://a
  c:
    image: x
    environment:
      PEER: http://a:80
";
    let plan = Case::new(cycle).plan();
    assert!(!plan.is_blocked());
    assert_eq!(plan.levels, [vec!["b", "c"], vec!["a"]]);
    let stated = cycle.replace(
        "  c:\n    image: x\n",
        "  c:\n    image: x\n    depends_on: [a]\n",
    );
    let plan = Case::new(&stated).plan();
    assert!(has(&plan, Code::DependsCycle));
    assert_eq!(plan.levels.len(), 0);

    for (condition, code) in [
        ("service_completed_successfully", Code::DependsJob),
        ("service_healthy", Code::NoProbe),
    ] {
        let plan = Case::new(&format!(
            "services:\n  a:\n    image: x\n    depends_on:\n      b:\n        condition: {condition}\n  b:\n    image: y\n"
        ))
        .plan();
        assert!(has(&plan, code), "{condition}");
    }
    let plan = Case::new(&one("    depends_on: [nope]\n")).plan();
    assert_eq!(blockers(&plan), ["web:5 depends-unknown"]);
}

#[test]
fn networks_become_one() {
    let file = |back: &str| {
        format!(
            "\
services:
  web:
    image: x
    networks: [front, back]
  db:
    image: y
    networks: [back]
  adminer:
    image: z
    networks: [front]
networks:
  front:
{back}"
        )
    };
    let plan = Case::new(&file("  back:\n")).plan();
    assert!(!plan.is_blocked());
    assert!(has(&plan, Code::NetworksMerged));
    let plan = Case::new(&file("  back:\n    internal: true\n")).plan();
    assert_eq!(blockers(&plan), ["-:14 network-partly-internal"]);
    let plan = Case::new(&file("")).plan();
    assert_eq!(blockers(&plan), ["-:2 network-undeclared"]);
    let plan = Case::new(&format!(
        "{}networks:\n  default:\n    internal: true\n",
        one("")
    ))
    .plan();
    assert!(plan.internal_network);
    assert!(!plan.is_blocked());
    let plan = Case::new(&format!(
        "{}networks:\n  proxy:\n    external: true\n",
        one("    networks: [proxy]\n")
    ))
    .plan();
    assert!(has(&plan, Code::RefusedKey));
}

#[test]
fn scaling_and_local_images_are_refused() {
    for body in [
        "    scale: 2\n",
        "    deploy:\n      replicas: 3\n",
        "    deploy:\n      mode: global\n",
        "    deploy:\n      resources:\n        reservations:\n          devices: [a]\n",
        "    pull_policy: never\n",
        "    pull_policy: build\n",
    ] {
        let plan = Case::new(&one(body)).plan();
        assert!(has(&plan, Code::RefusedKey), "{body}");
    }
    let plan = Case::new(&one(
        "    scale: 1\n    deploy:\n      replicas: 1\n      resources:\n        limits:\n          cpus: \"1\"\n    build: .\n",
    ))
    .plan();
    assert!(!plan.is_blocked());
    assert!(has(&plan, Code::BuildIgnored));
    let plan = Case::new("services:\n  web:\n    build: .\n").plan();
    assert_eq!(blockers(&plan), ["web:3 image-build"]);
    let plan = Case::new("services:\n  web:\n    image: zefir-build/a/b\n").plan();
    assert_eq!(blockers(&plan), ["web:3 image-invalid"]);
}

#[test]
fn traefik_labels_suggest_domains() {
    let plan = Case::new(&one(
        "    labels: [\"traefik.enable=true\", \"traefik.http.routers.w.rule=Host(`a.example`) || Host(`${NOPE}`)\", \"traefik.http.routers.x.rule=Host(`b.example`,`c.example`)\"]\n",
    ))
    .plan();
    // The variable of a label blocks nothing, and spoils only its own label.
    assert!(!plan.is_blocked());
    assert_eq!(
        service(&plan, "web").suggested_domains,
        ["b.example", "c.example"]
    );
}

#[test]
fn a_domain_belongs_to_one_service() {
    let plan = Case::new("services:\n  a:\n    image: x\n  b:\n    image: y\n")
        .service("a", |s| {
            (s.port, s.domains) = (Some(1), vec!["x.example".into()]);
        })
        .service("b", |s| {
            (s.port, s.domains) = (Some(1), vec!["X.example/".into()]);
        })
        .service("gone", |s| s.port = Some(1))
        .plan();
    assert_eq!(
        blockers(&plan),
        ["b:4 domain-repeated", "-:- choice-unknown"]
    );
}

#[test]
fn services_and_findings_are_bounded() {
    let services = |n: usize| {
        let service = "    image: x\n    foo: 1\n    bar: 1\n    baz: 1\n    qux: 1\n";
        let services: Vec<String> = (0..n).map(|i| format!("  s{i}:\n{service}")).collect();
        let services = services.concat();
        Case::new(&format!("services:\n{services}")).plan()
    };
    let plan = services(MAX_SERVICES);
    assert_eq!(plan.services.len(), MAX_SERVICES);
    assert_eq!(plan.findings.len(), MAX_FINDINGS);
    assert!(plan.hidden_findings > 0);
    assert!(plan.is_blocked());
    assert_eq!(
        blockers(&services(MAX_SERVICES + 1)),
        ["-:- too-many-services"]
    );
}

proptest! {
    /// Whatever key a credential is used in, no finding repeats it.
    #[test]
    fn findings_never_contain_a_credential(
        key in prop::sample::select(SERVICE_KEYS.iter().map(|(key, _)| *key).collect::<Vec<_>>()),
        form in prop::sample::select(vec![
            " $DB_PASS", " \"${DB_PASS}:/x\"", " [$DB_PASS]", " [\"a=$DB_PASS\"]", " [\"$DB_PASS=a\"]",
            "\n      A: $DB_PASS", "\n      default:\n        aliases: [$DB_PASS]",
            "\n      - type: $DB_PASS\n        source: $DB_PASS\n        target: $DB_PASS",
            "\n      - path: $DB_PASS\n        required: $DB_PASS\n        format: $DB_PASS",
            "\n      web:\n        condition: $DB_PASS\n        required: $DB_PASS",
            "\n      replicas: $DB_PASS\n      mode: $DB_PASS",
        ]),
    ) {
        let plan = Case::new(&one(&format!("    {key}:{form}\n"))).dotenv("DB_PASS=hunter2\n").plan();
        prop_assert!(!format!("{plan:?}").contains("hunter2"), "{:?}", plan);
        for finding in &plan.findings {
            prop_assert!(!finding.message().contains("hunter2"));
            prop_assert!(!finding.message().contains('?') || finding.code == Code::RefusedKey);
        }
    }
}
