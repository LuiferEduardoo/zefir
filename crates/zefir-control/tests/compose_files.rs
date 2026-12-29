//! Compose files written after the patterns projects publish, with what the
//! importer says about each: `tests/compose/<name>.yml` and `<name>.txt`.
//!
//! After a deliberate change, `ZEFIR_UPDATE_EXPECTED=1 cargo test -p
//! zefir-control --test compose_files` writes the `.txt` files again; read the
//! difference before committing it.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use zefir_control::compose::read_yaml;
use zefir_domain::ProjectName;
use zefir_domain::compose::{Choices, ComposePlan, Import, plan};
use zeroize::Zeroizing;

const DOTENV: &str = "POSTGRES_PASSWORD=hunter2\nAPI_TOKEN=hunter2\nDEBUG=1\n";

fn describe(plan: &ComposePlan) -> String {
    let mut out = String::new();
    for finding in &plan.findings {
        let line = finding.line.map_or("-".to_owned(), |line| line.to_string());
        let service = finding.service.as_deref().unwrap_or("-");
        writeln!(
            out,
            "{} {line} {service} [{}] {}",
            finding.level.as_str(),
            finding.code.as_str(),
            finding.message()
        )
        .unwrap();
    }
    writeln!(out, "order {:?}", plan.levels).unwrap();
    for service in &plan.services {
        let image = service.image.as_ref().map_or("-", |image| image.as_str());
        writeln!(
            out,
            "service {} {image} port={:?} probe={:?} {} command={:?}",
            service.name,
            service.port,
            service.probe_port,
            service.strategy.as_str(),
            service.command
        )
        .unwrap();
        for (name, variable) in &service.variables {
            let value = if variable.secret {
                "(secret)"
            } else {
                variable.value.as_str()
            };
            writeln!(out, "  {name}={value}").unwrap();
        }
        for volume in &service.volumes {
            writeln!(out, "  {volume}").unwrap();
        }
    }
    out
}

#[test]
fn files_become_what_was_recorded() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compose");
    let project = ProjectName::new("shop").unwrap();
    let env_files = |name: &str| -> BTreeMap<String, Zeroizing<String>> {
        let path = match name {
            "cache-worker" => ".env",
            "env-files" => "common.env",
            _ => return BTreeMap::new(),
        };
        [(path.to_owned(), Zeroizing::new(DOTENV.to_owned()))].into()
    };
    let mut files = 0;
    for entry in std::fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "yml") {
            continue;
        }
        files += 1;
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let described = describe(&plan(&Import {
            project: &project,
            file: &read_yaml(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            dotenv: DOTENV,
            env_files: &env_files(&name),
            choices: &Choices::default(),
        }));
        assert!(!described.contains("hunter2"), "{name}");
        let expected = path.with_extension("txt");
        if std::env::var_os("ZEFIR_UPDATE_EXPECTED").is_some() {
            std::fs::write(&expected, &described).unwrap();
        }
        let recorded = std::fs::read_to_string(&expected).unwrap();
        assert_eq!(described, recorded, "{name}");
    }
    assert_eq!(files, 10);
}
