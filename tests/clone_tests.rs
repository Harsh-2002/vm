//! Parser helpers used by `vm clone` to recover source metadata.

use vm::commands::clone::{extract_passwd_hash, extract_shell};

#[test]
fn passwd_hash_finds_quoted_hash() {
    let ud = "users:\n  - name: foo\n    passwd: \"$6$xx$abc\"\n";
    assert_eq!(extract_passwd_hash(ud).as_deref(), Some("$6$xx$abc"));
}

#[test]
fn passwd_hash_unquoted_works_too() {
    let ud = "    passwd: $6$xx$abc\n";
    assert_eq!(extract_passwd_hash(ud).as_deref(), Some("$6$xx$abc"));
}

#[test]
fn passwd_hash_returns_none_when_missing() {
    let ud = "users: []\n";
    assert!(extract_passwd_hash(ud).is_none());
}

#[test]
fn shell_picks_first_match() {
    let ud = "    shell: /bin/sh\n    shell: /bin/bash\n";
    assert_eq!(extract_shell(ud).as_deref(), Some("/bin/sh"));
}

#[test]
fn shell_none_when_absent() {
    assert!(extract_shell("users: []\n").is_none());
}
