//! Verify the cloud-init user-data we generate is well-formed and contains
//! every contract item: hostname, login user, password hash, SSH keys for
//! both user and root, the first-boot script, and the GRUB timeout.

use std::path::Path;
use vm::cloudinit::Seed;

// We can't actually run cloud-init in a test, but we can verify the YAML
// structure and confirm distro-agnostic guarantees.

fn user_data(seed: &Seed) -> String {
    // Use write_files (no genisoimage required) so tests run anywhere.
    let td = tempfile::tempdir().unwrap();
    let ci = td.path().join("ci");
    seed.write_files(&ci).expect("write_files should succeed");
    std::fs::read_to_string(ci.join("user-data")).expect("user-data written")
}

fn default_seed<'a>(name: &'a str, user: &'a str, shell: &'a str, keys: &'a [String]) -> Seed<'a> {
    Seed {
        vm_name: name,
        login_user: user,
        login_shell: shell,
        password_hash: "$6$abc$def",
        ssh_keys: keys,
        grub_timeout: Some(0),
        motd: None,
        upgrade: false,
        swap_mb: None,
        network: None,
    }
}

#[test]
fn user_data_starts_with_cloud_config_marker() {
    let keys = vec!["ssh-ed25519 AAAA test".to_string()];
    let s = default_seed("web01", "dev", "/bin/bash", &keys);
    let ud = user_data(&s);
    assert!(
        ud.starts_with("#cloud-config\n"),
        "must begin with #cloud-config marker"
    );
}

#[test]
fn reserved_word_vm_name_is_yaml_safe() {
    let keys = vec!["ssh-ed25519 AAAA test".to_string()];
    let s = default_seed("true", "u", "/bin/bash", &keys);
    let ud = user_data(&s);
    let parsed: serde_yaml::Value = serde_yaml::from_str(&ud).expect("valid YAML");
    assert_eq!(parsed["hostname"].as_str(), Some("true"));
}

#[test]
fn user_data_contains_hostname_and_user() {
    let keys = vec!["ssh-ed25519 AAAA test".to_string()];
    let s = default_seed("myhost", "myuser", "/bin/bash", &keys);
    let ud = user_data(&s);
    assert!(ud.contains("hostname: 'myhost'"));
    assert!(ud.contains("- name: myuser"));
    assert!(ud.contains("- name: root"));
}

#[test]
fn ssh_keys_present_for_both_user_and_root() {
    let keys = vec![
        "ssh-ed25519 AAAATESTKEY1 a@host".to_string(),
        "ssh-ed25519 AAAATESTKEY2 b@host".to_string(),
    ];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let ud = user_data(&s);

    // Both keys must appear at least twice (once for user, once for root)
    for key in &keys {
        let count = ud.matches(key.as_str()).count();
        assert!(
            count >= 2,
            "key '{key}' appears {count} times, expected ≥2 (user + root)"
        );
    }
    // `ssh_authorized_keys:` should appear at least twice (one block per user)
    let blocks = ud.matches("ssh_authorized_keys:").count();
    assert!(
        blocks >= 2,
        "expected 2 ssh-authorized-keys blocks, found {blocks}"
    );
}

#[test]
fn empty_ssh_key_list_still_valid_yaml() {
    let keys: Vec<String> = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let ud = user_data(&s);
    // Empty list must be `[]` not bare colon (YAML invalid otherwise)
    assert!(ud.contains("ssh_authorized_keys:"));
    let parsed: serde_yaml::Value =
        serde_yaml::from_str(&ud).expect("empty-key user-data must be valid YAML");
    assert_eq!(parsed["users"][0]["name"].as_str(), Some("u"));
    assert_eq!(parsed["users"][1]["name"].as_str(), Some("root"));
}

#[test]
fn password_hash_quoted_correctly() {
    let keys = vec![];
    let s = Seed {
        vm_name: "h",
        login_user: "u",
        login_shell: "/bin/bash",
        password_hash: "$6$saltyabc$hashhashhash",
        ssh_keys: &keys,
        grub_timeout: Some(0),
        motd: None,
        upgrade: false,
        swap_mb: None,
        network: None,
    };
    let ud = user_data(&s);
    assert!(
        ud.contains(r#"passwd: "$6$saltyabc$hashhashhash""#),
        "password hash must be in double quotes to survive YAML"
    );
}

#[test]
fn shell_is_passed_through() {
    let keys = vec![];
    let s = default_seed("h", "u", "/bin/sh", &keys); // Alpine case
    let ud = user_data(&s);
    assert!(
        ud.contains("shell: /bin/sh"),
        "Alpine shell /bin/sh must be in user-data"
    );
}

#[test]
fn firstboot_script_contains_grub_and_guest_agent() {
    let keys = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let ud = user_data(&s);
    assert!(
        ud.contains("/opt/vm-firstboot.sh"),
        "firstboot script path must be referenced"
    );
    assert!(
        ud.contains("GRUB_TIMEOUT"),
        "GRUB timeout logic must be embedded"
    );
    assert!(
        ud.contains("qemu-guest-agent"),
        "guest agent enable must be embedded"
    );
    // generic detection (no per-distro branches)
    assert!(ud.contains("systemctl"), "systemd branch must be present");
    assert!(ud.contains("rc-update"), "openrc branch must be present");
}

#[test]
fn grub_timeout_none_omits_the_block() {
    let keys = vec![];
    let s = Seed {
        vm_name: "h",
        login_user: "u",
        login_shell: "/bin/bash",
        password_hash: "$6$x$y",
        ssh_keys: &keys,
        grub_timeout: None,
        motd: None,
        upgrade: false,
        swap_mb: None,
        network: None,
    };
    let ud = user_data(&s);
    // When grub_timeout is None we pass an empty string to the script.
    // The script's `if [ -n "$T" ]` guards the whole block, so it's a no-op.
    // We check that the embedded TIMEOUT variable is empty.
    assert!(
        ud.contains(r#"T="""#),
        "with no grub_timeout, T should be empty"
    );
}

#[test]
fn seed_files_are_written_private() {
    use std::os::unix::fs::PermissionsExt;
    let td = tempfile::tempdir().unwrap();
    let ci = td.path().join("ci");
    let keys = vec![];
    let s = default_seed("h", "deployer", "/bin/bash", &keys);
    s.write_files(&ci).expect("write_files");
    for name in [".vmuser", "user-data", "meta-data"] {
        let mode = std::fs::metadata(ci.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "{name} must be 0600");
    }
    let iso_path = td.path().join("seed.iso");
    s.build_iso(&ci, &iso_path).expect("build_iso");
    let mode = std::fs::metadata(&iso_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "seed ISO must be 0600");
}

#[test]
fn vmuser_sidecar_written() {
    let td = tempfile::tempdir().unwrap();
    let ci = td.path().join("ci");
    let keys = vec![];
    let s = default_seed("h", "deployer", "/bin/bash", &keys);
    s.write_files(&ci).expect("write_files");
    let recorded = std::fs::read_to_string(ci.join(".vmuser")).expect(".vmuser written");
    assert_eq!(recorded.trim(), "deployer");
}

#[test]
fn yaml_indentation_is_consistent_for_user_blocks() {
    // The two users blocks (`- name: user` and `- name: root`) must be
    // at the same indent (2 spaces under `users:`). Otherwise YAML parses
    // weirdly or breaks cloud-init.
    let keys = vec!["ssh-ed25519 AAAA test".to_string()];
    let s = default_seed("h", "myuser", "/bin/bash", &keys);
    let ud = user_data(&s);

    let myuser_line = ud
        .lines()
        .find(|l| l.contains("- name: myuser"))
        .expect("user line");
    let root_line = ud
        .lines()
        .find(|l| l.contains("- name: root"))
        .expect("root line");
    let indent_of = |l: &str| l.len() - l.trim_start().len();
    assert_eq!(
        indent_of(myuser_line),
        indent_of(root_line),
        "user blocks must share indent.\n  {myuser_line}\n  {root_line}"
    );
}

#[test]
fn login_user_recovery_via_sidecar() {
    use std::path::PathBuf;
    use vm::cloudinit::login_user_of;
    use vm::config::Config;
    let td = tempfile::tempdir().unwrap();
    let cfg = Config {
        paths: vm::config::Paths {
            images: PathBuf::from(td.path()),
            vms: PathBuf::from(td.path()),
            cloudinit: PathBuf::from(td.path()),
            run: PathBuf::from(td.path()),
        },
        ..Default::default()
    };
    std::fs::create_dir_all(td.path().join("web01")).unwrap();
    std::fs::write(td.path().join("web01").join(".vmuser"), "deployer\n").unwrap();
    assert_eq!(login_user_of(&cfg, "web01"), Some("deployer".to_string()));
    assert_eq!(login_user_of(&cfg, "nonexistent"), None);
}

// ── MOTD ────────────────────────────────────────────────────────

fn seed_with_motd<'a>(keys: &'a [String], motd: &'a vm::config::Motd) -> Seed<'a> {
    Seed {
        vm_name: "h",
        login_user: "u",
        login_shell: "/bin/bash",
        password_hash: "$6$x$y",
        ssh_keys: keys,
        grub_timeout: Some(0),
        motd: Some(motd),
        upgrade: false,
        swap_mb: None,
        network: None,
    }
}

#[test]
fn motd_enabled_writes_profile_d_entry() {
    let keys: Vec<String> = vec![];
    let motd = vm::config::Motd::default();
    let s = seed_with_motd(&keys, &motd);
    let ud = user_data(&s);
    assert!(
        ud.contains("/etc/profile.d/vm-motd.sh"),
        "MOTD enabled must add a write_files entry for /etc/profile.d/vm-motd.sh\n{ud}"
    );
    assert!(
        ud.contains("permissions: '0755'"),
        "MOTD write_files entry must specify mode 0755"
    );
    // Bone of the script must be present after substitution.
    assert!(
        ud.contains("LABEL_ESC="),
        "MOTD body must inline LABEL_ESC line"
    );
    assert!(ud.contains("OK_ESC="), "MOTD body must inline OK_ESC line");
}

#[test]
fn motd_enabled_silences_distro_defaults_in_firstboot() {
    let keys: Vec<String> = vec![];
    let motd = vm::config::Motd::default();
    let s = seed_with_motd(&keys, &motd);
    let ud = user_data(&s);
    assert!(
        ud.contains("chmod -x /etc/update-motd.d"),
        "firstboot must disable update-motd.d when MOTD enabled"
    );
    assert!(
        ud.contains(": > /etc/motd"),
        "firstboot must truncate /etc/motd when MOTD enabled"
    );
}

#[test]
fn motd_disabled_omits_everything() {
    let keys: Vec<String> = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys); // motd = None
    let ud = user_data(&s);
    assert!(
        !ud.contains("/etc/profile.d/vm-motd.sh"),
        "MOTD disabled must NOT mention the vm-motd.sh path"
    );
    assert!(
        !ud.contains("chmod -x /etc/update-motd.d"),
        "MOTD disabled must NOT touch update-motd.d"
    );
}

#[test]
fn motd_script_template_is_pure_posix_sh() {
    // The on-disk template (before substitution) must be POSIX-only.
    // No bash-isms that would crash under /bin/sh on Alpine etc.
    let tpl = include_str!("../src/motd.sh");
    assert!(
        tpl.starts_with("#!/bin/sh"),
        "MOTD template must use /bin/sh"
    );
    assert!(!tpl.contains("<<<"), "no bash here-strings");
    assert!(!tpl.contains("[["), "no bash [[ ]] tests");
    assert!(
        !tpl.contains("${BASH"),
        "no bash-only ${{BASH...}} expansions"
    );
}

#[test]
fn motd_color_mode_propagates_to_script() {
    let keys: Vec<String> = vec![];
    let motd = vm::config::Motd {
        color: "never".into(),
        ..Default::default()
    };
    let s = seed_with_motd(&keys, &motd);
    let ud = user_data(&s);
    assert!(
        ud.contains("COLOR_MODE_DEFAULT=\"never\""),
        "motd.color = \"never\" must appear as COLOR_MODE_DEFAULT in the script"
    );
}

#[test]
fn motd_custom_palette_round_trips() {
    let keys: Vec<String> = vec![];
    let motd = vm::config::Motd {
        colors: vm::config::MotdColors {
            ok: "[0;34m".into(), // blue instead of green
            ..Default::default()
        },
        ..Default::default()
    };
    let s = seed_with_motd(&keys, &motd);
    let ud = user_data(&s);
    assert!(
        ud.contains("OK_ESC='[0;34m'"),
        "custom palette `ok` must land verbatim in the rendered script"
    );
    // The defaults stay for the unset ones.
    assert!(
        ud.contains("LABEL_ESC='[0;36m'"),
        "untouched palette fields must keep the defaults"
    );
}

// ── NTP / package upgrade / swap / network-config ──────────────

#[test]
fn ntp_module_is_always_emitted() {
    let keys: Vec<String> = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let ud = user_data(&s);
    assert!(ud.contains("ntp:"), "ntp: directive missing from user-data");
    assert!(ud.contains("enabled: true"), "ntp.enabled: true missing");
    assert!(
        ud.contains("pool.ntp.org"),
        "expected pool.ntp.org server entry"
    );
}

#[test]
fn package_update_always_on() {
    // Without this, `packages: [qemu-guest-agent]` randomly fails on
    // Debian/Ubuntu base images that ship with a stale apt cache —
    // and a missing agent kills `vm ip` (it queries via the agent).
    // Verified the regression on aether (1-in-2 boots failed); always-
    // on apt update fixes it. ~10–20 sec extra on first boot.
    let keys: Vec<String> = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let ud = user_data(&s);
    assert!(
        ud.contains("package_update: true"),
        "package_update must always be emitted"
    );
}

#[test]
fn package_upgrade_off_by_default() {
    let keys: Vec<String> = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let ud = user_data(&s);
    assert!(
        !ud.contains("package_upgrade: true"),
        "package_upgrade leaked into user-data with upgrade=false"
    );
}

#[test]
fn package_upgrade_flag_emits_directive() {
    let keys: Vec<String> = vec![];
    let mut s = default_seed("h", "u", "/bin/bash", &keys);
    s.upgrade = true;
    let ud = user_data(&s);
    assert!(
        ud.contains("package_upgrade: true"),
        "package_upgrade directive missing"
    );
}

#[test]
fn swap_block_present_when_swap_mb_set() {
    let keys: Vec<String> = vec![];
    let mut s = default_seed("h", "u", "/bin/bash", &keys);
    s.swap_mb = Some(2048);
    let ud = user_data(&s);
    assert!(
        ud.contains("SWAP_MB=\"2048\""),
        "firstboot swap block missing SWAP_MB=2048: {ud}"
    );
    assert!(
        ud.contains("/swapfile"),
        "firstboot swap block missing /swapfile reference"
    );
    assert!(
        ud.contains("mkswap /swapfile"),
        "firstboot swap block missing mkswap call"
    );
}

#[test]
fn swap_block_absent_when_none() {
    let keys: Vec<String> = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let ud = user_data(&s);
    assert!(
        !ud.contains("/swapfile"),
        "/swapfile must not be in user-data when swap_mb is None"
    );
}

#[test]
fn network_config_static_renders_addresses_gateway_dns() {
    let keys: Vec<String> = vec![];
    let dns = vec!["1.1.1.1".to_string(), "8.8.8.8".to_string()];
    let mut s = default_seed("h", "u", "/bin/bash", &keys);
    let net = vm::cloudinit::NetworkCfg {
        ip_cidr: "10.1.1.50/24",
        gateway: "10.1.1.1",
        dns: &dns,
    };
    s.network = Some(net);

    let td = tempfile::tempdir().unwrap();
    let ci = td.path().join("ci");
    s.write_files(&ci).expect("write_files should succeed");

    let netcfg = std::fs::read_to_string(ci.join("network-config"))
        .expect("network-config file must be written when Seed.network is Some");
    assert!(netcfg.contains("version: 2"), "missing version: 2");
    assert!(netcfg.contains("dhcp4: false"), "missing dhcp4: false");
    assert!(netcfg.contains("10.1.1.50/24"), "missing static address");
    assert!(
        netcfg.contains("to: default"),
        "expected routes: form (not deprecated gateway4)"
    );
    assert!(netcfg.contains("via: 10.1.1.1"), "missing gateway via");
    assert!(netcfg.contains("\"1.1.1.1\""), "missing first DNS");
    assert!(netcfg.contains("\"8.8.8.8\""), "missing second DNS");
    assert!(
        !netcfg.contains("gateway4"),
        "must not use the deprecated `gateway4:` form: {netcfg}"
    );
}

#[test]
fn network_config_absent_for_pure_dhcp() {
    let keys: Vec<String> = vec![];
    let s = default_seed("h", "u", "/bin/bash", &keys);
    let td = tempfile::tempdir().unwrap();
    let ci = td.path().join("ci");
    s.write_files(&ci).expect("write_files should succeed");
    assert!(
        !ci.join("network-config").exists(),
        "no `--ip` ⇒ no network-config file (preserves DHCP behaviour)"
    );
}

// Sanity-keep so we don't accidentally remove the Path import.
#[test]
fn ensure_path_compiles() {
    let _: &Path = std::path::Path::new("/");
}
