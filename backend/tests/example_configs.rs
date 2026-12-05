use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Command,
};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const EXAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../config/examples");
const DEMO: &str = include_str!("../../config/examples/minimal-sim.toml");
const USERS: &str = "users.toml.example";

fn overlay(base: &mut toml::Value, fragment: toml::Value) {
    match (base, fragment) {
        (toml::Value::Table(base), toml::Value::Table(fragment)) => {
            for (key, value) in fragment {
                match base.get_mut(&key) {
                    Some(current) => overlay(current, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, fragment) => *base = fragment,
    }
}

fn references(value: &toml::Value, names: &mut BTreeSet<String>) {
    match value {
        toml::Value::String(value) => {
            for reference in value.split("${").skip(1) {
                let (name, _) = reference
                    .split_once('}')
                    .expect("close environment reference");
                assert!(!name.is_empty(), "empty environment variable reference");
                names.insert(name.to_owned());
            }
        }
        toml::Value::Table(fields) => fields.values().for_each(|value| references(value, names)),
        toml::Value::Array(values) => values.iter().for_each(|value| references(value, names)),
        _ => {}
    }
}

#[test]
fn example_fragments_overlay_the_demo_without_losing_topology() {
    let mut base: toml::Value = toml::from_str(DEMO).unwrap();
    let expected = base.clone();
    overlay(
        &mut base,
        toml::from_str("[auth]\nmode = \"network\"\n[narrative]\nprovider = \"anthropic\"")
            .unwrap(),
    );
    for key in ["site", "inverter", "server", "history"] {
        assert_eq!(base[key], expected[key]);
    }
    assert_eq!(base["auth"]["mode"].as_str(), Some("network"));
    assert_eq!(base["narrative"]["provider"].as_str(), Some("anthropic"));
}

#[test]
fn every_example_passes_the_real_check_config_command() {
    let env_example = fs::read_to_string(Path::new(ROOT).join(".env.example")).unwrap();
    let variables: BTreeMap<_, _> = env_example
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, value) = line.split_once('=').expect("KEY= syntax");
            assert!(value.is_empty(), ".env.example must leave {name} empty");
            Some((name, "example-value"))
        })
        .collect();
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(EXAMPLES).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = name.to_str().unwrap();
        assert!(
            entry.file_type().unwrap().is_file(),
            "unexpected example entry {name}"
        );
        let contents = fs::read_to_string(entry.path()).unwrap();
        let parsed = toml::from_str(&contents).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut referenced = BTreeSet::new();
        references(&parsed, &mut referenced);
        for variable in referenced {
            assert!(
                variables.contains_key(variable.as_str()),
                "{name}: missing {variable} in .env.example"
            );
            seen.insert(variable);
        }

        let scratch = tempfile::tempdir().unwrap();
        let config = scratch.path().join("config.toml");
        let contents = match name {
            USERS => {
                fs::write(scratch.path().join("users.toml"), contents).unwrap();
                let auth = fs::read_to_string(Path::new(EXAMPLES).join("auth.toml")).unwrap();
                let mut demo = toml::from_str(DEMO).unwrap();
                overlay(&mut demo, toml::from_str(&auth).unwrap());
                toml::to_string(&demo).unwrap()
            }
            "auth.toml"
            | "llm-ollama.toml"
            | "llm-openai-compatible.toml"
            | "llm-anthropic.toml" => {
                let mut demo = toml::from_str(DEMO).unwrap();
                overlay(&mut demo, parsed);
                toml::to_string(&demo).unwrap()
            }
            _ => contents,
        };
        fs::write(&config, contents).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_bess-dashboard"))
            .arg("check-config")
            .arg("--config")
            .arg(&config)
            .env_remove("BESS_BIND")
            .envs(&variables)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        seen.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        variables.keys().copied().collect()
    );
}

#[test]
fn check_config_lists_registered_types_for_an_unknown_source() {
    let scratch = tempfile::tempdir().unwrap();
    let config = scratch.path().join("config.toml");
    fs::write(
        &config,
        DEMO.replace("type = \"simulated\"", "type = \"unknown_driver\""),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_bess-dashboard"))
        .arg("check-config")
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Unknown telemetry source type \"unknown_driver\""),
        "{error}"
    );
    assert!(
        error.contains("simulated, foxess_cloud, modbus_tcp, mqtt"),
        "{error}"
    );
    assert!(!error.contains("template_inverter"));
}

#[test]
fn check_config_validates_provider_selection_and_warns_for_monitor_only_sites() {
    let scratch = tempfile::tempdir().unwrap();
    let config = scratch.path().join("config.toml");
    let run = |tables| {
        fs::write(&config, format!(
            "[[site]]\nid = \"test-site\"\nname = \"Test site\"\n{tables}"
        )).unwrap();
        Command::new(env!("CARGO_BIN_EXE_bess-dashboard"))
            .args(["check-config", "--config"])
            .arg(&config)
            .env_remove("BESS_BIND")
            .output()
            .unwrap()
    };
    let octopus = "[[site.energy_provider]]\ntype = \"octopus\"\napi_key = \"\"\n\
        account_number = \"A-PLACEHOLDER\"\nsupply_point = \"0000000000000\"\n";

    let unknown = run("[[site.energy_provider]]\ntype = \"unknown_provider\"\n");
    let message = String::from_utf8_lossy(&unknown.stderr);
    assert!(!unknown.status.success());
    assert!(message.contains("Unknown energy provider type \"unknown_provider\""));
    assert!(message.contains("Registered values: octopus"));

    let duplicate = format!("{octopus}\n{octopus}");
    let duplicate = run(&duplicate);
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("supports only one energy provider"));

    let mixed = format!("{octopus}\n[site.octopus]\napi_key = \"\"\n\
        account_number = \"A-PLACEHOLDER\"\nsupply_point = \"0000000000000\"\n");
    let mixed = run(&mixed);
    assert!(!mixed.status.success());
    assert!(String::from_utf8_lossy(&mixed.stderr).contains("supports only one energy provider"));

    let monitor_only = run(octopus);
    assert!(monitor_only.status.success());
    assert!(String::from_utf8_lossy(&monitor_only.stderr).contains("no controllable inverter"));
}
