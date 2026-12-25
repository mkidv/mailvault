// SPDX-License-Identifier: MIT

//! End-to-end CLI tests executing the real `mailvault` binary across all subcommands.

use std::process::Command;

use mailvault::prelude::*;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mailvault"))
}

fn create_sample_pst(path: &std::path::Path) {
    let mut io = fs_io::create_rw(path).unwrap();
    let mut store = MapiStoreMut::create(&mut io, "CLI Test Store", CryptMethod::Permute).unwrap();
    let inbox = store.inbox_nid.unwrap();
    let m1 = MapiMessage::new("Invoice 2023")
        .sender("Alice", "alice@mki.dev")
        .to("Bob", "bob@mki.dev")
        .body_plain("Invoice body 2023")
        .attachment(MapiAttachment::new(
            "inv2023.pdf",
            "application/pdf",
            b"%PDF-1.4 sample".to_vec(),
        ))
        .sent_at_unix(1_680_000_000) // 2023
        .message_id("<inv-2023@mki.dev>");
    let m2 = MapiMessage::new("Report 2024")
        .sender("Bob", "bob@mki.dev")
        .body_plain("Report body 2024")
        .sent_at_unix(1_715_000_000) // 2024
        .message_id("<rep-2024@mki.dev>");
    store.add_messages_batch(inbox, &[m1, m2]).unwrap();
    store.flush().unwrap();
}

#[test]
fn test_cli_inspect_check_archive_split_convert_extract_unlock() {
    let dir = tempfile::tempdir().unwrap();
    let src_pst = dir.path().join("Mailbox.pst");
    create_sample_pst(&src_pst);

    // 1. inspect
    let out = bin()
        .args(["inspect", src_pst.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "inspect failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("CLI Test Store"));
    assert!(stdout.contains("Inbox"));

    // 2. check (full + --fast)
    assert!(
        bin()
            .args(["check", src_pst.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        bin()
            .args(["check", "--fast", src_pst.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );

    // 3. archive: same-file must fail with non-zero exit code
    let same = bin()
        .args([
            "archive",
            src_pst.to_str().unwrap(),
            src_pst.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!same.status.success());

    // 4. archive --dry-run must NOT create destination file
    let dry_dst = dir.path().join("dry.pst");
    assert!(
        bin()
            .args([
                "archive",
                src_pst.to_str().unwrap(),
                dry_dst.to_str().unwrap(),
                "--dry-run",
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(!dry_dst.exists());

    // 5. archive real + refuse overwrite without --overwrite + allow with --overwrite
    let arch_dst = dir.path().join("archived_2024.pst");
    assert!(
        bin()
            .args([
                "archive",
                src_pst.to_str().unwrap(),
                arch_dst.to_str().unwrap(),
                "--year",
                "2024",
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(arch_dst.exists());
    // Must refuse overwrite without --overwrite
    assert!(
        !bin()
            .args([
                "archive",
                src_pst.to_str().unwrap(),
                arch_dst.to_str().unwrap(),
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );
    // Must succeed with --overwrite
    assert!(
        bin()
            .args([
                "archive",
                src_pst.to_str().unwrap(),
                arch_dst.to_str().unwrap(),
                "--overwrite",
                "--best-effort",
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );

    // 6. split --by-year with default prefix derived from source stem ("Mailbox")
    let split_dir = dir.path().join("parts");
    assert!(
        bin()
            .args([
                "split",
                src_pst.to_str().unwrap(),
                "-o",
                split_dir.to_str().unwrap(),
                "--by-year",
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(split_dir.join("Mailbox_2023.pst").exists());
    assert!(split_dir.join("Mailbox_2024.pst").exists());
    // Refuses overwrite without --overwrite
    assert!(
        !bin()
            .args([
                "split",
                src_pst.to_str().unwrap(),
                "-o",
                split_dir.to_str().unwrap(),
                "--by-year",
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );

    // 7. convert -> MBOX + check MBOX + extract + unlock --dry-run
    let mbox_dst = dir.path().join("out.mbox");
    assert!(
        bin()
            .args([
                "convert",
                src_pst.to_str().unwrap(),
                "-o",
                mbox_dst.to_str().unwrap(),
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        bin()
            .args(["check", mbox_dst.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );

    let att_dir = dir.path().join("atts");
    assert!(
        bin()
            .args([
                "extract",
                src_pst.to_str().unwrap(),
                "-o",
                att_dir.to_str().unwrap(),
                "-q",
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(att_dir.join("Inbox").is_dir());

    assert!(
        bin()
            .args(["unlock", "--dry-run", src_pst.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );

    // 8. check on corrupted PST must return exit code 2
    let bad_pst = dir.path().join("bad.pst");
    std::fs::write(&bad_pst, b"NOT_A_PST_FILE_AT_ALL_0000").unwrap();
    let bad_status = bin()
        .args(["check", bad_pst.to_str().unwrap()])
        .status()
        .unwrap();
    assert_eq!(bad_status.code(), Some(2));
}
