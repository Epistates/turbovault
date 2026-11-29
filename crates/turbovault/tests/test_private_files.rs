//! What the server keeps for itself, and what it trusts, is private to the
//! user it runs as: other local users can neither read a bearer token file
//! nor add a token to it.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

fn token_file(mode: u32) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("tokens.txt");
    std::fs::write(&path, format!("{}\n", "a".repeat(40))).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    (dir, path)
}

#[test]
fn a_token_file_other_users_can_open_is_refused() {
    for mode in [0o666, 0o644, 0o640, 0o620, 0o604, 0o602] {
        let (_dir, path) = token_file(mode);
        let refused = turbovault::security::read_bearer_tokens(&path).unwrap_err();
        assert!(refused.contains("chmod 600"), "{mode:o}: {refused}");
    }
}

#[test]
fn a_private_token_file_is_read() {
    for mode in [0o600, 0o400] {
        let (_dir, path) = token_file(mode);
        let tokens = turbovault::security::read_bearer_tokens(&path).unwrap();
        assert_eq!(tokens, vec!["a".repeat(40)], "{mode:o}");
    }
}
