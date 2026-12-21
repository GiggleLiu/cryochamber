use super::*;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

const BOUNDARY: &str = "cryoboundary123";

/// Workspace with one discoverable chamber, wrapped in the real router so the
/// tests exercise routing, the body limit and the security layer too.
fn setup() -> (tempfile::TempDir, axum::Router, String) {
    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()));
    app.refresh();
    let id = app.chambers.read().unwrap().keys().next().unwrap().clone();
    (
        tmp,
        crate::hub::build_router_with_config(app, crate::hub::config::HubConfig::default()),
        id,
    )
}

/// The repo has no multipart client helper, so build the wire format by hand.
fn multipart_body(boundary: &str, filename: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn text_only_body(boundary: &str) -> Vec<u8> {
    format!("--{boundary}\r\ncontent-disposition: form-data; name=\"note\"\r\n\r\nhello\r\n--{boundary}--\r\n")
        .into_bytes()
}

async fn upload(router: &axum::Router, id: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/chambers/{id}/uploads"))
        .header("host", "127.0.0.1")
        .header("x-cryo-csrf", "1")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, bytes.to_vec())
}

async fn get(router: &axum::Router, uri: &str) -> axum::response::Response {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", "127.0.0.1")
        .body(Body::empty())
        .unwrap();
    router.clone().oneshot(req).await.unwrap()
}

#[tokio::test]
async fn upload_then_download_roundtrip() {
    let (_tmp, router, id) = setup();
    let (status, body) = upload(
        &router,
        &id,
        multipart_body(BOUNDARY, "report.pdf", b"%PDF-fake"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], true);
    let markdown = v["markdown"].as_str().expect("markdown");
    assert!(
        markdown.starts_with("[report.pdf](/api/chambers/"),
        "got {markdown}"
    );
    assert!(markdown.contains("/files/"), "got {markdown}");

    let url = markdown
        .rsplit_once("](")
        .and_then(|(_, rest)| rest.strip_suffix(')'))
        .expect("url in markdown");
    let resp = get(&router, url).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .contains("attachment"));
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), b"%PDF-fake");
}

#[tokio::test]
async fn upload_with_a_255_byte_filename_keeps_its_extension() {
    let (_tmp, router, id) = setup();
    let original = format!("{}.pdf", "a".repeat(251));
    assert_eq!(original.len(), 255);
    let (status, body) = upload(
        &router,
        &id,
        multipart_body(BOUNDARY, &original, b"long name contents"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stored = stored_name(&body);
    assert!(stored.len() <= MAX_STORED_NAME_BYTES);
    assert!(stored.ends_with(".pdf"));
    assert_eq!(safe_name(&stored), stored);

    let response = get(&router, &format!("/api/chambers/{id}/files/{stored}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), b"long name contents");
}

#[tokio::test]
async fn retry_repairs_an_existing_truncated_attachment() {
    let (tmp, router, id) = setup();
    let body = multipart_body(BOUNDARY, "report.pdf", b"complete contents");
    let (status, response) = upload(&router, &id, body.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let stored = stored_name(&response);
    let path = tmp.path().join("alpha/messages/attachments").join(&stored);
    std::fs::write(&path, b"truncated").unwrap();

    let (status, _) = upload(&router, &id, body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(std::fs::read(path).unwrap(), b"complete contents");
}

#[tokio::test]
async fn traversal_names_404_without_fs_access() {
    let (tmp, router, id) = setup();
    // Upload once so `<chamber>/messages/attachments/` actually exists —
    // otherwise every traversal would 404 on the missing directory instead of
    // on the containment check, and the test would prove nothing.
    let (status, _) = upload(&router, &id, multipart_body(BOUNDARY, "seed.txt", b"seed")).await;
    assert_eq!(status, StatusCode::OK);
    // `<chamber>/cryo.toml` is exactly two levels above the attachments dir,
    // so `../../cryo.toml` would read a real secret-bearing file (it can hold
    // a provider API key) if the name were joined naively.
    assert!(tmp.path().join("alpha").join("cryo.toml").exists());

    for name in [
        "..%2F..%2Fcryo.toml",
        "..%2Fcryo.toml",
        ".hidden",
        "..%2F..%2F..%2Fetc%2Fpasswd",
    ] {
        let resp = get(&router, &format!("/api/chambers/{id}/files/{name}")).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "name {name}");
    }
}

/// The stored name the upload response advertises.
fn stored_name(body: &[u8]) -> String {
    let v: serde_json::Value = serde_json::from_slice(body).unwrap();
    v["name"].as_str().expect("name").to_string()
}

#[tokio::test]
#[cfg(unix)]
async fn a_symlinked_attachment_cannot_read_outside_the_chamber() {
    // Sanitizing the *name* stops textual `../` traversal but says nothing
    // about what an existing entry points at. `cryo.toml` may hold a provider
    // API key, and a scoped invite must not be able to fetch it through a
    // symlink someone dropped into the attachments directory.
    let (tmp, router, id) = setup();
    let (status, _) = upload(&router, &id, multipart_body(BOUNDARY, "seed.txt", b"seed")).await;
    assert_eq!(status, StatusCode::OK);

    let chamber = tmp.path().join("alpha");
    let secret = chamber.join("cryo.toml");
    assert!(secret.exists(), "the test needs a real file to point at");
    let attachments = chamber.join("messages").join("attachments");
    std::os::unix::fs::symlink(&secret, attachments.join("leak.toml")).unwrap();

    // The name itself is a legal single segment, so the refusal below is the
    // containment check and not the sanitizer.
    assert_eq!(
        crate::hub::routes::files::safe_name("leak.toml"),
        "leak.toml"
    );
    let resp = get(&router, &format!("/api/chambers/{id}/files/leak.toml")).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "a symlink out of the attachments directory must not be served"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn a_symlinked_attachments_directory_is_refused_both_ways() {
    // The whole directory can be swapped for a symlink, which would make every
    // read and every write land wherever it points.
    let (tmp, router, id) = setup();
    let (status, body) = upload(&router, &id, multipart_body(BOUNDARY, "seed.txt", b"seed")).await;
    assert_eq!(status, StatusCode::OK);
    let seeded = stored_name(&body);

    // Positive control: the download works while the directory is real.
    let resp = get(&router, &format!("/api/chambers/{id}/files/{seeded}")).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Now move the store outside the chamber and symlink the directory to it.
    let chamber = tmp.path().join("alpha");
    let attachments = chamber.join("messages").join("attachments");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::rename(&attachments, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &attachments).unwrap();
    assert!(
        elsewhere.join(&seeded).exists(),
        "the file is still reachable through the link, so a naive read would succeed"
    );

    let resp = get(&router, &format!("/api/chambers/{id}/files/{seeded}")).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "download through a symlinked attachments directory must be refused"
    );
    let (status, _) = upload(&router, &id, multipart_body(BOUNDARY, "new.txt", b"new")).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "upload into a symlinked attachments directory must be refused"
    );
}

#[tokio::test]
async fn upload_past_the_chamber_quota_is_507() {
    // A leaked invite otherwise has an unbounded disk-exhaustion primitive:
    // the per-file cap says nothing about how many files may be stored.
    let (tmp, router, id) = setup();
    let (status, _) = upload(&router, &id, multipart_body(BOUNDARY, "seed.txt", b"seed")).await;
    assert_eq!(status, StatusCode::OK, "positive control before the quota");

    // A sparse file: quota-sized on paper, ~nothing on disk.
    let attachments = tmp
        .path()
        .join("alpha")
        .join("messages")
        .join("attachments");
    let hog = std::fs::File::create(attachments.join("hog.bin")).unwrap();
    hog.set_len(crate::hub::routes::files::MAX_ATTACHMENTS_DIR_BYTES)
        .unwrap();
    drop(hog);

    let (status, _) = upload(&router, &id, multipart_body(BOUNDARY, "next.txt", b"next")).await;
    assert_eq!(
        status,
        StatusCode::INSUFFICIENT_STORAGE,
        "a chamber at its quota must refuse further uploads"
    );
}

#[tokio::test]
async fn oversized_upload_is_413() {
    let (_tmp, router, id) = setup();
    let big = vec![b'x'; crate::hub::routes::files::MAX_ATTACHMENT_BYTES + 1];
    let (status, _body) = upload(&router, &id, multipart_body(BOUNDARY, "big.bin", &big)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn missing_file_field_is_400() {
    let (_tmp, router, id) = setup();
    let (status, _body) = upload(&router, &id, text_only_body(BOUNDARY)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn upload_to_unknown_chamber_is_404() {
    let (_tmp, router, _id) = setup();
    let (status, _body) = upload(
        &router,
        "no-such-chamber",
        multipart_body(BOUNDARY, "report.pdf", b"x"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn safe_name_sanitizes_and_falls_back() {
    use crate::hub::routes::files::safe_name;
    assert_eq!(safe_name("report.pdf"), "report.pdf");
    assert_eq!(safe_name("a b/c.txt"), "a_b_c.txt");
    assert_eq!(safe_name(".hidden"), "hidden");
    // Whatever a traversal-shaped name maps to, it can never be one.
    let escaped = safe_name("../../etc/passwd");
    assert!(!escaped.contains('/'), "got {escaped}");
    assert!(!escaped.starts_with('.'), "got {escaped}");
    assert_eq!(safe_name("..."), "attachment");
    assert_eq!(safe_name(""), "attachment");
}

#[test]
fn active_content_types_are_downgraded_to_octet_stream_for_attachments() {
    for name in [
        "page.html",
        "page.htm",
        "page.xhtml",
        "app.js",
        "app.mjs",
        "pic.svg",
    ] {
        assert_eq!(
            attachment_content_type(name),
            "application/octet-stream",
            "{name}"
        );
    }
    assert_eq!(attachment_content_type("pic.png"), "image/png");
    assert_eq!(attachment_content_type("doc.pdf"), "application/pdf");
    // Case is not a loophole, and only the *last* extension decides.
    assert_eq!(
        attachment_content_type("pic.SVG"),
        "application/octet-stream"
    );
    assert_eq!(
        attachment_content_type("PAGE.HTML"),
        "application/octet-stream"
    );
    assert_eq!(attachment_content_type("x.svg.png"), "image/png");
    assert_eq!(
        attachment_content_type("x.png.svg"),
        "application/octet-stream"
    );
}

/// The header the route actually emits. Downgrading in a helper is worth
/// nothing if the call site drifts back to `mime_for`, so this drives the real
/// router: upload, then fetch the stored attachment and read its headers.
#[tokio::test]
async fn served_attachments_never_carry_an_active_content_type() {
    let (_tmp, router, id) = setup();
    for (upload_name, expected_type) in [
        ("page.html", "application/octet-stream"),
        ("pic.SVG", "application/octet-stream"),
        ("pic.png", "image/png"),
    ] {
        let (status, body) = upload(
            &router,
            &id,
            multipart_body(BOUNDARY, upload_name, upload_name.as_bytes()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "upload {upload_name}");
        let stored = stored_name(&body);
        assert!(stored.ends_with(upload_name), "stored {stored}");

        let resp = get(&router, &format!("/api/chambers/{id}/files/{stored}")).await;
        assert_eq!(resp.status(), StatusCode::OK, "get {stored}");
        assert_eq!(
            resp.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some(expected_type),
            "content-type for {upload_name}"
        );
        assert!(
            resp.headers()
                .get("content-disposition")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .contains("attachment"),
            "content-disposition for {upload_name}"
        );
    }
}

/// The share route serves a real chamber-local artifact (a report the agent
/// produced on disk), with a safe content type and attachment disposition.
#[tokio::test]
async fn chamber_file_serves_an_articles_pdf() {
    let (tmp, router, id) = setup();
    let chamber = tmp.path().join("alpha");
    std::fs::create_dir_all(chamber.join("articles")).unwrap();
    std::fs::write(chamber.join("articles/review.pdf"), b"%PDF-fake").unwrap();

    let resp = get(
        &router,
        &format!("/api/chambers/{id}/file?path=articles/review.pdf"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/pdf")
    );
    assert!(
        resp.headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .contains("attachment"),
        "chamber files are downloads"
    );
    assert_eq!(
        resp.headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("9")
    );
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(body.to_vec(), b"%PDF-fake");
}

#[tokio::test]
async fn chamber_file_serves_existing_nested_attachments() {
    let (tmp, router, id) = setup();
    let chamber = tmp.path().join("alpha");
    let attachments = chamber.join("messages/attachments/imported");
    std::fs::create_dir_all(&attachments).unwrap();
    std::fs::write(attachments.join("diagram.png"), b"image bytes").unwrap();

    let url =
        format!("/api/chambers/{id}/file?path=messages%2Fattachments%2Fimported%2Fdiagram.png");
    let response = get(&router, &url).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"image bytes");

    #[cfg(unix)]
    {
        let article = chamber.join("articles/diagram.png");
        std::fs::create_dir(article.parent().unwrap()).unwrap();
        std::fs::write(&article, b"other directory").unwrap();
        std::fs::remove_file(attachments.join("diagram.png")).unwrap();
        std::os::unix::fs::symlink(&article, attachments.join("diagram.png")).unwrap();
        assert_eq!(get(&router, &url).await.status(), StatusCode::NOT_FOUND);
    }
}

/// Traversal must not work: `..` components, absolute paths and escapes
/// outside the chamber all 404, as does anything outside the shareable
/// directories (config, notes, the mailbox).
#[tokio::test]
async fn chamber_file_rejects_escape_and_non_shareable_paths() {
    let (tmp, router, id) = setup();
    let chamber = tmp.path().join("alpha");
    std::fs::create_dir_all(chamber.join("articles")).unwrap();
    std::fs::write(chamber.join("articles/review.pdf"), b"%PDF").unwrap();
    std::fs::write(chamber.join("cryo.toml"), b"agent = \"pi\"").unwrap();
    std::fs::create_dir_all(chamber.join("messages/inbox")).unwrap();
    std::fs::write(chamber.join("messages/inbox/secret.md"), b"nope").unwrap();

    for bad in [
        "articles/../cryo.toml",
        "articles/..%2Fcryo.toml",
        "..%2Fcryo.toml",
        "/etc/passwd",
        "cryo.toml",
        "messages/inbox/secret.md",
        "articles", // a directory, not a file
        "articles/missing.pdf",
        "", // empty path
    ] {
        let resp = get(&router, &format!("/api/chambers/{id}/file?path={bad}")).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "path {bad:?}");
    }

    // A symlink inside articles pointing outside the chamber is not served.
    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside.pdf");
        std::fs::write(&outside, b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, chamber.join("articles/link.pdf")).unwrap();
        let resp = get(
            &router,
            &format!("/api/chambers/{id}/file?path=articles/link.pdf"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "symlink escape");
    }
}

/// The disposition filename is sanitized: quotes and control characters from
/// the on-disk name must not leak into the header.
#[tokio::test]
async fn chamber_file_sanitizes_the_disposition_filename() {
    let (tmp, router, id) = setup();
    let chamber = tmp.path().join("alpha");
    std::fs::create_dir_all(chamber.join("articles")).unwrap();
    std::fs::write(chamber.join("articles/a\"b\nc.pdf"), b"%PDF").unwrap();

    let resp = get(
        &router,
        &format!("/api/chambers/{id}/file?path=articles/a%22b%0Ac.pdf"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cd = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap();
    assert_eq!(cd, "attachment; filename=\"abc.pdf\"", "header: {cd:?}");
}

#[test]
fn disposition_filename_never_returns_an_empty_fallback() {
    assert_eq!(disposition_filename("\"\n"), "download");
}

#[tokio::test]
async fn chamber_file_encodes_a_non_ascii_disposition_filename() {
    let (tmp, router, id) = setup();
    let chamber = tmp.path().join("alpha");
    std::fs::create_dir_all(chamber.join("articles")).unwrap();
    std::fs::write(chamber.join("articles/综述.pdf"), b"%PDF").unwrap();
    let path = urlencoding::encode("articles/综述.pdf");

    let resp = get(&router, &format!("/api/chambers/{id}/file?path={path}")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cd = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap();
    assert!(cd.contains("filename=\"download.pdf\""), "header: {cd:?}");
    assert!(
        cd.contains("filename*=UTF-8''%E7%BB%BC%E8%BF%B0.pdf"),
        "header: {cd:?}"
    );
}

#[test]
fn round67_p3_5_attachments_quota_counts_nested_site_subdirectories_without_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let att_dir = tmp.path().join("attachments");
    let site_dir = att_dir.join("0123456789abcdef");
    std::fs::create_dir_all(&site_dir).unwrap();
    std::fs::write(att_dir.join("flat.bin"), vec![0u8; 100]).unwrap();
    std::fs::write(site_dir.join("42-0_plot.png"), vec![1u8; 250]).unwrap();
    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside.bin");
        std::fs::write(&outside, vec![2u8; 999]).unwrap();
        std::os::unix::fs::symlink(&outside, site_dir.join("escape.bin")).unwrap();
    }
    assert_eq!(
        attachments_bytes(&att_dir),
        350,
        "R67-P3-5: attachment quota must count nested site-namespaced files while ignoring symlinks"
    );
}

#[test]
fn round78_p2_4_store_attachment_pinned_after_delete_or_reset_returns_conflict() {
    // 1. Deleted chamber: `store_attachment_pinned` returns 409 Conflict and
    //    never recreates the deleted directory or `.cryo/`.
    {
        let tmp = tempfile::tempdir().unwrap();
        let chamber = tmp.path().join("alpha");
        std::fs::create_dir_all(&chamber).unwrap();
        std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();

        let dir_pin = crate::lifecycle::ChamberDirPin::capture(&chamber).unwrap();
        let gen0 = crate::lifecycle::chamber_generation_checked(dir_pin.canonical_path()).unwrap();

        std::fs::remove_dir_all(&chamber).unwrap();
        let err = store_attachment_pinned(&dir_pin, &gen0, "deadbeef_a.bin", b"data").unwrap_err();
        assert_eq!(err, StatusCode::CONFLICT);
        assert!(
            !chamber.exists(),
            "store_attachment_pinned must not recreate a deleted chamber directory"
        );
    }

    // 2. Generation rotated by reset: `store_attachment_pinned` returns 409
    //    Conflict and writes nothing into the new generation's attachments dir.
    {
        let tmp = tempfile::tempdir().unwrap();
        let chamber = tmp.path().join("beta");
        std::fs::create_dir_all(&chamber).unwrap();
        std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();

        let dir_pin = crate::lifecycle::ChamberDirPin::capture(&chamber).unwrap();
        let gen0 = crate::lifecycle::chamber_generation_checked(dir_pin.canonical_path()).unwrap();

        crate::lifecycle::archive_runtime(&chamber).unwrap();
        let err = store_attachment_pinned(&dir_pin, &gen0, "deadbeef_b.bin", b"data").unwrap_err();
        assert_eq!(err, StatusCode::CONFLICT);
        assert!(
            !chamber.join("messages/attachments/deadbeef_b.bin").exists(),
            "store_attachment_pinned must not write across a generation boundary"
        );
    }
}

#[tokio::test]
async fn round79_p2_5_and_p3_3_upload_across_semaphore_reset_and_quota_depth_overflow_fail_closed()
{
    // 1. R79-P2-5: Hold all upload concurrency permits so an incoming HTTP
    //    upload queues BEFORE acquiring a permit; reset the chamber on disk
    //    while it is waiting; release permits -> upload MUST fail with 409
    //    Conflict without writing into the new generation.
    {
        let (tmp, router, id) = setup();
        let chamber = tmp.path().join("alpha");

        let p1 = upload_slots().acquire().await.unwrap();
        let p2 = upload_slots().acquire().await.unwrap();

        let router_clone = router.clone();
        let id_clone = id.clone();
        let upload_task = tokio::spawn(async move {
            upload(
                &router_clone,
                &id_clone,
                multipart_body(BOUNDARY, "queued.bin", b"queued-bytes"),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        assert!(
            !upload_task.is_finished(),
            "upload should be waiting on the upload concurrency semaphore"
        );

        // Reset chamber on disk while upload is queued behind the semaphore.
        crate::lifecycle::archive_runtime(&chamber).unwrap();
        drop(p1);
        drop(p2);

        let (status, _) = upload_task.await.unwrap();
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "upload queued across a reset must fail with 409 Conflict"
        );
        assert!(
            !chamber.join("messages/attachments").exists(),
            "rejected upload must not create attachments in the new generation"
        );
    }

    // 2. R79-P3-3: Deeply nested subdirectory exceeding `MAX_ATTACHMENTS_SCAN_DEPTH`
    //    causes fallible quota scan to fail closed instead of silently returning 0.
    {
        let tmp = tempfile::tempdir().unwrap();
        let att_dir = tmp.path().join("attachments");
        let deep = att_dir.join("d1/d2/d3/d4/d5");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("hidden.bin"), b"12345").unwrap();

        let pin = crate::lifecycle::ChamberDirPin::capture(&att_dir).unwrap();
        assert!(
            attachments_bytes_in_pin(&pin).is_err(),
            "attachments quota scan must fail closed when nesting exceeds scan depth"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round81_upload_cancellation_retains_memory_permit_until_blocking_worker_exits() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CleanupTestUploadGuards(PathBuf);
    impl Drop for CleanupTestUploadGuards {
        fn drop(&mut self) {
            if let Ok(mut m) = TEST_UPLOAD_STORE_HOOKS.lock() {
                m.remove(&self.0);
            }
            if let Ok(mut m) = TEST_UPLOAD_SLOTS_OVERRIDES.lock() {
                m.remove(&self.0);
            }
        }
    }

    let (tmp, router, id) = setup();
    let chamber = tmp.path().join("alpha");
    let canon = chamber.canonicalize().unwrap();
    let _cleanup = CleanupTestUploadGuards(canon.clone());

    // Use a test-private 1-permit semaphore keyed by this chamber's canonical
    // path so concurrent upload tests can NEVER cause a false positive
    // (Round 85 P3-6).
    let private_slots = Arc::new(tokio::sync::Semaphore::new(1));
    TEST_UPLOAD_SLOTS_OVERRIDES
        .lock()
        .unwrap()
        .insert(canon.clone(), private_slots.clone());

    let entered = Arc::new(tokio::sync::Notify::new());
    let exited = Arc::new(tokio::sync::Notify::new());
    let exited_flag = Arc::new(AtomicBool::new(false));
    TEST_UPLOAD_STORE_HOOKS.lock().unwrap().insert(
        canon,
        (entered.clone(), exited.clone(), exited_flag.clone()),
    );

    // Hold `.reset.lock` so the upload's blocking publication worker blocks
    // AFTER reading the multipart body and taking ownership of `OwnedSemaphorePermit`.
    let reset_lock = crate::lifecycle::chamber_reset_lock(&chamber).unwrap();
    let router_clone = router.clone();
    let id_clone = id.clone();
    let upload_task = tokio::spawn(async move {
        upload(
            &router_clone,
            &id_clone,
            multipart_body(BOUNDARY, "held.bin", b"owned-permit-bytes"),
        )
        .await
    });

    // Wait deterministically until the blocking worker has taken ownership of
    // `_slot` and is blocked on `.reset.lock`.
    tokio::time::timeout(std::time::Duration::from_secs(3), entered.notified())
        .await
        .expect("upload blocking worker must enter store_attachment_pinned");
    assert_eq!(
        private_slots.available_permits(),
        0,
        "upload worker must hold the sole test-private upload permit"
    );

    // Abort the HTTP handler task while the blocking worker is still blocked!
    upload_task.abort();
    let _ = upload_task.await;
    tokio::task::yield_now().await;
    assert!(
        !exited_flag.load(Ordering::SeqCst),
        "blocking worker holding the upload permit must still be alive while .reset.lock is held"
    );
    assert_eq!(
        private_slots.available_permits(),
        0,
        "aborting HTTP handler must NOT release memory permit while blocking worker still owns payload"
    );

    // Release `.reset.lock` -> blocking worker finishes, drops `_slot`, and
    // notifies `exited`.
    let exit_fut = exited.notified();
    drop(reset_lock);
    tokio::time::timeout(std::time::Duration::from_secs(3), exit_fut)
        .await
        .expect("blocking worker must finish and release permit once .reset.lock drops");
    assert!(exited_flag.load(Ordering::SeqCst));
    assert_eq!(
        private_slots.available_permits(),
        1,
        "test-private upload permit must be released once blocking worker exits"
    );
}
