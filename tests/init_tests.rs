use vm::commands::init::yaml_inline;

#[test]
fn yaml_inline_quotes_colon_space_and_reserved_words() {
    assert_eq!(yaml_inline("a: b"), "'a: b'");
    assert_eq!(yaml_inline("path with space"), "'path with space'");
    assert_eq!(yaml_inline("true"), "'true'");
    assert_eq!(yaml_inline("ubuntu:24.04"), "'ubuntu:24.04'");
    assert_eq!(yaml_inline("br0"), "br0");
    assert_eq!(yaml_inline("/var/lib/vm/vms"), "/var/lib/vm/vms");
}

#[test]
fn render_config_parses_values_with_awkward_characters() {
    use vm::commands::init::{render_config, WizardAnswers};
    use vm::config::Config;
    let dns = vec!["1.1.1.1".to_string()];
    let rendered = render_config(WizardAnswers {
        network_mode: "user",
        bridge: "br0",
        dns: &dns,
        distro: "debian:13",
        cpus: 2,
        memory_gb: 4,
        disk_gb: 50,
        autostart: true,
        grub_timeout: 0,
        vnc_bind: "127.0.0.1",
        ssh_keys: &[],
        images_path: "/data/vm images",
        vms_path: "/data/vms",
        cloudinit_path: "/data/cloudinit",
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yml");
    std::fs::write(&path, rendered).unwrap();
    let cfg = Config::load(Some(&path)).expect("rendered config must parse");
    assert_eq!(cfg.paths.images.to_str(), Some("/data/vm images"));
    assert_eq!(cfg.defaults.distro, "debian:13");
    assert_eq!(cfg.network.mode, vm::config::NetworkMode::User);
    assert_eq!(cfg.network.bridge, "br0");
}
