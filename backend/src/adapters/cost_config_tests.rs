use super::toml_config::TomlConfig;
use crate::ports::{ConfigRepo, ConfigStore};

#[test]
fn tariff_round_trip_and_absent_table_stays_absent() {
    let path = std::env::temp_dir().join(format!("cost-tariff-{}.toml", std::process::id()));
    let base =
        "[server]\nws_addr = '127.0.0.1:0'\npoll_ms = 1000\n[[site]]\nid = 's'\nname = 'Home'\n";
    for table in [
        "",
        "[site.tariff]\noffpeak = ['23:30-05:30', '13:00-14:00']\n",
    ] {
        std::fs::write(&path, format!("{base}{table}")).unwrap();
        let repo = TomlConfig { path: path.clone() };
        let cfg = repo.load().unwrap();
        repo.save(&cfg).unwrap();
        let once = std::fs::read_to_string(&path).unwrap();
        let loaded = repo.load().unwrap();
        assert_eq!(loaded.sites[0].tariff, cfg.sites[0].tariff);
        assert_eq!(once.contains("[site.tariff]"), !table.is_empty());
        if table.is_empty() {
            assert!(!once.contains("offpeak"));
            assert!(cfg.sites[0].tariff.is_none());
        } else {
            assert_eq!(
                loaded.sites[0].tariff.as_ref().unwrap().offpeak,
                ["23:30-05:30", "13:00-14:00"]
            );
        }
        repo.save(&loaded).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), once);
    }
    std::fs::write(
        &path,
        format!("{base}[site.tariff]\noffpeak = ['25:00-05:30']\n"),
    )
    .unwrap();
    assert!(TomlConfig { path: path.clone() }.load().is_err());
    std::fs::remove_file(path).unwrap();
}
