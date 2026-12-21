use super::*;

#[test]
fn markdown_links_detects_image_syntax_bang() {
    let body = "text [a](/one) then ![b](/two)";
    let links = markdown_links(body);
    assert_eq!(links.len(), 2);
    assert_eq!(&body[links[0].span.clone()], "/one");
    assert_eq!(links[0].bang_at, None);
    assert_eq!(&body[links[1].span.clone()], "/two");
    assert_eq!(body.as_bytes()[links[1].bang_at.unwrap()], b'!');
}

#[test]
fn resolve_local_attachment_accepts_chamber_files_only() {
    let dir = tempfile::tempdir().unwrap();
    let attach = dir.path().join("messages/attachments");
    std::fs::create_dir_all(&attach).unwrap();
    std::fs::write(attach.join("qubit.png"), b"png").unwrap();

    assert!(resolve_local_attachment(dir.path(), "messages/attachments/qubit.png").is_some());
    // Not files / not local.
    assert!(resolve_local_attachment(dir.path(), "messages/attachments").is_none());
    assert!(resolve_local_attachment(dir.path(), "missing.png").is_none());
    assert!(resolve_local_attachment(dir.path(), "https://example.com/a.png").is_none());
    assert!(resolve_local_attachment(dir.path(), "/uploads/a.png").is_none());
    assert!(resolve_local_attachment(dir.path(), "").is_none());
}

#[test]
fn resolve_local_attachment_never_exposes_credentials_or_escapes_chamber() {
    let dir = tempfile::tempdir().unwrap();
    let cryo = dir.path().join(".cryo");
    std::fs::create_dir_all(&cryo).unwrap();
    std::fs::write(cryo.join("credentials"), b"[api]\nkey=secret\n").unwrap();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, b"nope").unwrap();
    let chamber = dir.path().join("chamber");
    std::fs::create_dir_all(&chamber).unwrap();

    // A private credential must never be uploadable.
    assert!(resolve_local_attachment(dir.path(), ".cryo/credentials").is_none());
    std::fs::write(dir.path().join("cryo.toml"), "provider secret").unwrap();
    assert!(resolve_local_attachment(dir.path(), "cryo.toml").is_none());
    std::os::unix::fs::symlink(dir.path().join("cryo.toml"), dir.path().join("config.txt"))
        .unwrap();
    assert!(resolve_local_attachment(dir.path(), "config.txt").is_none());
    // Traversal out of the chamber is refused.
    assert!(resolve_local_attachment(&chamber, "../outside.txt").is_none());
}

#[test]
fn resolve_local_attachment_refuses_symlink_escape() {
    // A symlink inside the chamber pointing at the credentials file (or
    // anywhere outside) must not become uploadable.
    let dir = tempfile::tempdir().unwrap();
    let chamber = dir.path().join("chamber");
    std::fs::create_dir_all(chamber.join(".cryo")).unwrap();
    std::fs::write(chamber.join(".cryo/credentials"), b"[api]\nkey=secret\n").unwrap();
    let secret = dir.path().join("outside-secret.txt");
    std::fs::write(&secret, b"top secret").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, chamber.join("link-out.txt")).unwrap();
        std::os::unix::fs::symlink(chamber.join(".cryo/credentials"), chamber.join("link-rc"))
            .unwrap();
        assert!(
            resolve_local_attachment(&chamber, "link-out.txt").is_none(),
            "symlink out of the chamber must be refused"
        );
        assert!(
            resolve_local_attachment(&chamber, "link-rc").is_none(),
            "symlink to a private credential must be refused"
        );
    }
}

#[test]
fn matching_open_bracket_pairs_by_depth() {
    let body = "[![alt](thumb.png)](full.png)";
    // The outer `]` at 18 matches the `[` at 0, not the inner one at 2.
    assert_eq!(matching_open_bracket(body, 18), Some(0));
    assert_eq!(matching_open_bracket(body, 6), Some(2));
    assert_eq!(matching_open_bracket("no brackets]", 11), None);
}
