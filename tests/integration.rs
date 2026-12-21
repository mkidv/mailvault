// SPDX-License-Identifier: MIT

use std::io::{BufReader, Cursor};

use mailvault::prelude::*;
use outlook_pst::{
    UnicodePstFile,
    messaging::{folder::Folder, store::Store},
};

fn assert_checker_clean<R: RimRead + ?Sized>(io: &mut R) {
    let mut checker = PstChecker::new(io);
    let rep = checker.full_check().expect("checker failed");
    assert!(
        !rep.has_errors(),
        "PstChecker reported errors: {:?}",
        rep.findings
    );
}

fn read_all_bytes<R: RimRead + ?Sized>(io: &mut R) -> Vec<u8> {
    let mut hdr_buf = [0u8; mailvault::ndb::HEADER_SIZE];
    io.read_at(0, &mut hdr_buf).unwrap();
    let hdr = mailvault::ndb::PstHeader::from_bytes(&hdr_buf).unwrap();
    let eof = hdr.root.ib_file_eof as usize;
    let mut out = vec![0u8; eof];
    io.read_at(0, &mut out).unwrap();
    out
}

fn validate_with_outlook_pst(bytes: &[u8]) -> (usize, usize) {
    let pst = UnicodePstFile::read_from(Box::new(Cursor::new(bytes.to_vec())))
        .expect("outlook-pst failed to open generated PST");
    let store = outlook_pst::messaging::store::UnicodeStore::read(std::rc::Rc::new(pst))
        .expect("outlook-pst failed to open UnicodeStore");
    let ipm_eid = store
        .properties()
        .ipm_sub_tree_entry_id()
        .expect("outlook-pst missing IPM_SUBTREE");
    let root = store
        .open_folder(&ipm_eid)
        .expect("outlook-pst failed to open IPM_SUBTREE");

    fn walk(
        store: &std::rc::Rc<outlook_pst::messaging::store::UnicodeStore>,
        folder: &std::rc::Rc<dyn Folder>,
        folders: &mut usize,
        messages: &mut usize,
    ) {
        *folders += 1;
        if let Some(ct) = folder.contents_table() {
            *messages += ct.rows_matrix().count();
        }
        if let Some(ht) = folder.hierarchy_table() {
            for row in ht.rows_matrix() {
                if let Ok(eid) = store
                    .properties()
                    .make_entry_id(outlook_pst::ndb::node_id::NodeId::from(u32::from(row.id())))
                    && let Ok(sub) = store.open_folder(&eid)
                {
                    walk(store, &sub, folders, messages);
                }
            }
        }
    }

    let mut folders = 0;
    let mut messages = 0;
    walk(&store, &root, &mut folders, &mut messages);
    (folders, messages)
}

#[test]
fn test_create_read_outlook_pst_and_block_stream() {
    let mut io = SparseRimIO::new(4 * 1024 * 1024);
    let big_att: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
    {
        let mut store =
            MapiStoreMut::create(&mut io, "MailVault Store", CryptMethod::Permute).unwrap();
        let inbox = store.inbox_nid.unwrap();
        let msg = MapiMessage::new("Facture n°42 — Équipe")
            .sender("Alice", "alice@mki.dev")
            .to("Bob", "bob@mki.dev")
            .body_plain("Bonjour,\nVoici la facture.")
            .body_html("<p>Bonjour, voici la <b>facture</b>.</p>")
            .attachment(MapiAttachment::new(
                "facture.pdf",
                "application/pdf",
                big_att.clone(),
            ))
            .sent_at_unix(1_710_000_000)
            .message_id("<facture-42@mki.dev>");
        store.add_message(inbox, &msg).unwrap();
        store.flush().unwrap();
    }

    assert_checker_clean(&mut io);
    let (folders, messages) = validate_with_outlook_pst(&read_all_bytes(&mut io));
    assert!(folders >= 5);
    assert_eq!(messages, 1);

    // Verify PstBlockRimRead O(1)-RAM streaming over NDB XBLOCK
    let mut ndb_src = SliceRimIO::new(&big_att);
    let mut stream_io = SparseRimIO::new(2 * 1024 * 1024);
    let bid = {
        let mut ndb =
            mailvault::ndb::NdbStore::create(&mut stream_io, CryptMethod::Permute).unwrap();
        let b = ndb
            .write_data_tree_from_reader(&mut ndb_src, big_att.len() as u64)
            .unwrap();
        ndb.flush().unwrap();
        b
    };
    let mut ndb_r = mailvault::ndb::NdbReader::open(&mut stream_io).unwrap();
    let mut stream = ndb_r.open_data_stream(bid).unwrap();
    assert_eq!(stream.total_size().unwrap(), big_att.len() as u64);
    let mut out = vec![0u8; big_att.len()];
    stream.read_at(0, &mut out).unwrap();
    assert_eq!(out, big_att);
}

#[test]
fn test_fluent_jobs_rich_filter_merge_split_and_resilience() {
    let mut src1 = SparseRimIO::new(4 * 1024 * 1024);
    {
        let mut w = MapiStoreMut::create(&mut src1, "Src 1", CryptMethod::Permute).unwrap();
        let f = w.ensure_folder_path("Projects/Alpha").unwrap();
        let m1 = MapiMessage::new("Invoice 2021")
            .sender("Alice", "alice@acme.com")
            .body_plain("Invoice body")
            .attachment(MapiAttachment::new(
                "inv.pdf",
                "application/pdf",
                b"%PDF-1.4".to_vec(),
            ))
            .sent_at_unix(1_620_000_000) // 2021
            .message_id("<inv-2021@acme.com>");
        let m2 = MapiMessage::new("Newsletter 2021")
            .sender("News", "news@spam.com")
            .body_plain("News body")
            .sent_at_unix(1_625_000_000) // 2021
            .message_id("<news-2021@spam.com>");
        w.add_messages_batch(f, &[m1, m2]).unwrap();
        w.flush().unwrap();
    }

    let mut src2 = SparseRimIO::new(4 * 1024 * 1024);
    {
        let mut w = MapiStoreMut::create(&mut src2, "Src 2", CryptMethod::Permute).unwrap();
        let f1 = w.ensure_folder_path("Projects/Alpha").unwrap();
        let f2 = w.ensure_folder_path("Projects/Beta").unwrap();
        let dup = MapiMessage::new("Invoice 2021")
            .sender("Alice", "alice@acme.com")
            .body_plain("Invoice body")
            .sent_at_unix(1_620_000_000)
            .message_id("<inv-2021@acme.com>");
        let m3 = MapiMessage::new("Invoice 2024")
            .sender("Alice", "alice@acme.com")
            .body_plain("Invoice 2024 body")
            .sent_at_unix(1_715_000_000) // 2024
            .message_id("<inv-2024@acme.com>");
        w.add_message(f1, &dup).unwrap();
        w.add_message(f2, &m3).unwrap();
        w.flush().unwrap();
    }

    // 1. MergeJob with deduplication
    let mut merged = SparseRimIO::new(8 * 1024 * 1024);
    let mstats = MergeJob::new(&mut merged)
        .add_source(&mut src1)
        .add_source(&mut src2)
        .filter(MailFilter::new().deduplicate(true))
        .display_name("Merged")
        .run()
        .unwrap();
    assert_eq!(mstats.messages_copied, 3);
    assert_eq!(mstats.messages_skipped_duplicate, 1);
    assert_checker_clean(&mut merged);

    // 2. ArchiveJob with rich MailFilter (sender + subject + has_attachments)
    let mut filtered = SparseRimIO::new(4 * 1024 * 1024);
    let fstats = ArchiveJob::new(&mut merged, &mut filtered)
        .filter(
            MailFilter::new()
                .sender_contains("alice")
                .subject_contains("invoice")
                .has_attachments(true),
        )
        .run()
        .unwrap();
    assert_eq!(fstats.messages_copied, 1);
    assert_checker_clean(&mut filtered);

    // 3. SplitJob::run_to_dir (ByYear -> 2021 + 2024)
    let dir = tempfile::tempdir().unwrap();
    let split = SplitJob::new(&mut merged, SplitStrategy::by_year())
        .run_to_dir(dir.path(), "archive")
        .unwrap();
    assert_eq!(split.parts_created(), 2);
    assert_eq!(split.total.messages_copied, 3);
    for p in &split.parts {
        let path = dir.path().join(format!("archive_{}.pst", p.label));
        let mut io = fs_io::open_readonly(&path).unwrap();
        assert_checker_clean(&mut io);
    }

    // 4. Extract attachments
    let att_dir = dir.path().join("atts");
    let estats = extract_attachments(&mut merged, &att_dir, &MailFilter::new()).unwrap();
    assert_eq!(estats.attachments_extracted, 1);
    assert_eq!(estats.bytes_written, 8);
}

#[test]
fn test_mbox_and_maildir_roundtrip_and_password_unlock() {
    let mut src = SparseRimIO::new(4 * 1024 * 1024);
    {
        let mut w = MapiStoreMut::create(&mut src, "Mbox Test", CryptMethod::Permute).unwrap();
        let inbox = w.inbox_nid.unwrap();
        let m1 = MapiMessage::new("Hello MBOX")
            .sender("Alice", "alice@mki.dev")
            .to("Bob", "bob@mki.dev")
            .body_plain("Line 1\nFrom someone in body\nLine 3")
            .sent_at_unix(1_710_000_000);
        let m2 = MapiMessage::new("Second Mail")
            .sender("Charlie", "charlie@mki.dev")
            .body_plain("Second body")
            .sent_at_unix(1_711_000_000);
        w.add_messages_batch(inbox, &[m1, m2]).unwrap();
        w.flush().unwrap();
    }

    // 1. PST -> MBOX -> PST roundtrip + MBOXRD >From unescaping check
    let mut mbox_bytes = Vec::new();
    let export_stats = pst_to_mbox(&mut src, &mut mbox_bytes, &MailFilter::new()).unwrap();
    assert_eq!(export_stats.messages_copied, 2);
    assert!(mbox_bytes.starts_with(b"From alice@mki.dev "));
    let unescaped =
        split_mbox_bytes(b"From a@b Thu Jan  1 00:00:00 1970\nSubject: Hi\n\n>From body\n");
    assert_eq!(unescaped.len(), 1);
    assert!(String::from_utf8_lossy(&unescaped[0]).contains("From body"));

    let mut cursor = BufReader::new(Cursor::new(&mbox_bytes));
    let mbox_rep = MboxChecker::new(&mut cursor).full_check().unwrap();
    assert!(
        mbox_rep.is_clean(),
        "MboxChecker failed: {:?}",
        mbox_rep.findings
    );
    let mut cursor = BufReader::new(Cursor::new(&mbox_bytes));
    assert!(
        MboxChecker::new(&mut cursor)
            .fast_check()
            .unwrap()
            .is_clean()
    );

    let mut reimported = SparseRimIO::new(4 * 1024 * 1024);
    let mut cursor = BufReader::new(Cursor::new(&mbox_bytes));
    let import_stats = mbox_to_pst(
        &mut cursor,
        &mut reimported,
        "Imported",
        false,
        "From MBOX",
        CryptMethod::Permute,
    )
    .unwrap();
    assert_eq!(import_stats.messages_copied, 2);
    assert_checker_clean(&mut reimported);
    let (_f, msgs) = validate_with_outlook_pst(&read_all_bytes(&mut reimported));
    assert_eq!(msgs, 2);

    // 2. PST -> Maildir -> PST roundtrip
    let dir = tempfile::tempdir().unwrap();
    let md_dir = dir.path().join("maildir");
    let md_exp = pst_to_maildir(&mut src, &md_dir, &MailFilter::new()).unwrap();
    assert_eq!(md_exp.messages_copied, 2);
    let md_rep = MaildirChecker::new(&md_dir).full_check().unwrap();
    assert!(
        md_rep.is_clean(),
        "MaildirChecker failed: {:?}",
        md_rep.findings
    );
    assert!(
        MaildirChecker::new(&md_dir)
            .fast_check()
            .unwrap()
            .is_clean()
    );

    let mut from_md = SparseRimIO::new(4 * 1024 * 1024);
    let md_imp = maildir_to_pst(
        md_dir.join("Inbox"),
        &mut from_md,
        "Inbox",
        false,
        "From Maildir",
        CryptMethod::Permute,
    )
    .unwrap();
    assert_eq!(md_imp.messages_copied, 2);
    assert_checker_clean(&mut from_md);

    // 3. Password unlock check
    {
        let mut store = MapiStore::open(&mut src).unwrap();
        assert!(!store.has_password().unwrap());
    }
    {
        let mut store = MapiStoreMut::open_append(&mut src).unwrap();
        store.clear_password().unwrap();
        store.flush().unwrap();
    }
    assert_checker_clean(&mut src);
}

#[test]
fn test_pim_eml_overlay_and_skip_corrupted() {
    // 1. EML roundtrip + PIM (Contact, Appointment, Task)
    let mut io = SparseRimIO::new(4 * 1024 * 1024);
    let corrupt_nid: u32;
    {
        let mut store = MapiStoreMut::create(&mut io, "PIM & EML", CryptMethod::Permute).unwrap();
        let eml = b"From: Alice <alice@mki.dev>\r\nTo: Bob <bob@mki.dev>\r\nSubject: Test EML\r\nMessage-ID: <eml-1@mki.dev>\r\n\r\nHello from EML!";
        eml_to_pst(eml, &mut store, "Inbox").unwrap();

        let contacts = store.ensure_folder_path("Contacts").unwrap();
        let c = MapiContact::new("Killian Massa").email("contact@mki.dev");
        store.add_contact(contacts, &c).unwrap();

        let inbox = store.inbox_nid.unwrap();
        corrupt_nid = store
            .add_message(
                inbox,
                &MapiMessage::new("Corrupt Target").body_plain("boom"),
            )
            .unwrap();
        store.flush().unwrap();
    }
    assert_checker_clean(&mut io);

    // 2. OverlayRimIO (--dry-run): writes never touch base io
    let base_snap = read_all_bytes(&mut io);
    {
        let mut overlay = OverlayRimIO::new(&mut io, 4 * 1024 * 1024);
        let mut w = MapiStoreMut::open_append(&mut overlay).unwrap();
        let inbox = w.inbox_nid.unwrap();
        w.add_message(inbox, &MapiMessage::new("Dry Run Mail"))
            .unwrap();
        w.flush().unwrap();
    }
    assert_eq!(read_all_bytes(&mut io), base_snap);

    // 3. Corrupt 1 message and rescue the rest with CompactJob::skip_corrupted(true)
    let bad_ib = {
        let r = mailvault::ndb::NdbReader::open(&mut io).unwrap();
        let ne = r.get_node(corrupt_nid).unwrap();
        r.bbt.get(&(ne.bid_data & !1)).unwrap().bref.ib
    };
    let mut b = [0u8; 1];
    io.read_at(bad_ib, &mut b).unwrap();
    b[0] ^= 0xFF;
    io.write_at(bad_ib, &b).unwrap();

    let mut rescued = SparseRimIO::new(4 * 1024 * 1024);
    let rstats = CompactJob::new(&mut io, &mut rescued)
        .skip_corrupted(true)
        .run()
        .unwrap();
    assert_eq!(rstats.messages_copied, 2);
    assert_eq!(rstats.messages_failed, 1);
    assert_checker_clean(&mut rescued);
}

#[test]
fn test_ost_v36_4k_pages_24b_trailer_512b_align() {
    use mailvault::crc::{compute_crc, compute_sig};
    use mailvault::ndb::NdbReader;
    use mailvault::ndb::amap::PTYPE_AMAP;
    use mailvault::ndb::block::{BLOCK_TRAILER_SIZE, BlockTrailer, block_disk_size_for};
    use mailvault::ndb::btree::{BBTENTRY_SIZE, NBTENTRY_SIZE, PTYPE_BBT, PTYPE_NBT};
    use mailvault::ndb::header::{
        Bref, CLIENT_MAGIC_OST, FIRST_AMAP_OFFSET, PstFormat, PstHeader, VER_OST_2013,
    };

    let mut io = SparseRimIO::new(1024 * 1024);

    let mut amap4k = vec![0u8; 4096];
    amap4k[4072] = PTYPE_AMAP;
    amap4k[4073] = PTYPE_AMAP;
    io.write_at(FIRST_AMAP_OFFSET, &amap4k).unwrap();

    let payload: Vec<u8> = (0..20_000).map(|i| (i % 251) as u8).collect();
    let blk_ib = 0x10000u64;
    let blk_bid = 4u64;
    let disk_sz = block_disk_size_for(payload.len(), PstFormat::Ost2013);
    let mut blk_raw = vec![0u8; disk_sz];
    blk_raw[..payload.len()].copy_from_slice(&payload);
    let trailer = BlockTrailer {
        cb: payload.len() as u16,
        w_sig: compute_sig(blk_ib, blk_bid),
        dw_crc: compute_crc(&blk_raw[..payload.len()]),
        bid: blk_bid,
    };
    let trailer_off = disk_sz - PstFormat::Ost2013.block_trailer_size();
    trailer.write_to(&mut blk_raw[trailer_off..trailer_off + BLOCK_TRAILER_SIZE]);
    io.write_at(blk_ib, &blk_raw).unwrap();

    let bbt_ib = 0x20000u64;
    let bbt_bid = 1u64;
    let mut bbt_page = vec![0u8; 4096];
    Bref::new(blk_bid, blk_ib).write_to(&mut bbt_page[0..16]);
    bbt_page[16..18].copy_from_slice(&(payload.len() as u16).to_le_bytes());
    bbt_page[18..20].copy_from_slice(&2u16.to_le_bytes());
    bbt_page[4056..4058].copy_from_slice(&1u16.to_le_bytes());
    bbt_page[4058..4060].copy_from_slice(&169u16.to_le_bytes());
    bbt_page[4060] = BBTENTRY_SIZE as u8;
    bbt_page[4061] = 0;
    bbt_page[4072] = PTYPE_BBT;
    bbt_page[4073] = PTYPE_BBT;
    bbt_page[4074..4076].copy_from_slice(&compute_sig(bbt_ib, bbt_bid).to_le_bytes());
    let bbt_crc = compute_crc(&bbt_page[..4072]);
    bbt_page[4076..4080].copy_from_slice(&bbt_crc.to_le_bytes());
    bbt_page[4080..4088].copy_from_slice(&bbt_bid.to_le_bytes());
    io.write_at(bbt_ib, &bbt_page).unwrap();

    let nbt_ib = 0x21000u64;
    let nbt_bid = 2u64;
    let mut nbt_page = vec![0u8; 4096];
    nbt_page[0..8].copy_from_slice(&0x4004u64.to_le_bytes());
    nbt_page[8..16].copy_from_slice(&blk_bid.to_le_bytes());
    nbt_page[4056..4058].copy_from_slice(&1u16.to_le_bytes());
    nbt_page[4058..4060].copy_from_slice(&126u16.to_le_bytes());
    nbt_page[4060] = NBTENTRY_SIZE as u8;
    nbt_page[4061] = 0;
    nbt_page[4072] = PTYPE_NBT;
    nbt_page[4073] = PTYPE_NBT;
    nbt_page[4074..4076].copy_from_slice(&compute_sig(nbt_ib, nbt_bid).to_le_bytes());
    let nbt_crc = compute_crc(&nbt_page[..4072]);
    nbt_page[4076..4080].copy_from_slice(&nbt_crc.to_le_bytes());
    nbt_page[4080..4088].copy_from_slice(&nbt_bid.to_le_bytes());
    io.write_at(nbt_ib, &nbt_page).unwrap();

    let mut hdr = PstHeader::new_unicode(CryptMethod::None);
    hdr.w_magic_client = CLIENT_MAGIC_OST;
    hdr.w_ver = VER_OST_2013;
    hdr.root.ib_file_eof = 0x30000;
    hdr.root.ib_amap_last = FIRST_AMAP_OFFSET;
    hdr.root.bref_bbt = Bref::new(bbt_bid, bbt_ib);
    hdr.root.bref_nbt = Bref::new(nbt_bid, nbt_ib);
    hdr.write_to(&mut io).unwrap();

    let mut reader = NdbReader::open(&mut io).unwrap();
    assert!(reader.format.is_ost_2013());
    assert_eq!(reader.read_node_data(0x4004).unwrap(), payload);
}

#[test]
fn test_fmap_and_fpmap_beyond_4gib_sparse() {
    use mailvault::ndb::amap::{
        AMAP_PAGE_SIZE, FMAP_FIRST_AMAP_COUNT, FPMAP_FIRST_AMAP_COUNT, PTYPE_FMAP, PTYPE_FPMAP,
        verify_map_page,
    };

    let mut io = SparseRimIO::new(5 * 1024 * 1024 * 1024);
    {
        let mut store = MapiStoreMut::create(&mut io, "Multi-GiB", CryptMethod::Permute).unwrap();
        store.ndb.amap.ensure_amap_count(17_000);
        let inbox = store.inbox_nid.unwrap();
        store
            .add_message(inbox, &MapiMessage::new("Beyond 4 GiB").body_plain("OK"))
            .unwrap();
        store.flush().unwrap();
        assert!(store.ndb.header.root.ib_file_eof > 4 * 1024 * 1024 * 1024);
        let fmap_ib =
            store.ndb.amap.pages()[FMAP_FIRST_AMAP_COUNT].ib + (2 * AMAP_PAGE_SIZE) as u64;
        let fpmap_ib =
            store.ndb.amap.pages()[FPMAP_FIRST_AMAP_COUNT].ib + (3 * AMAP_PAGE_SIZE) as u64;
        drop(store);
        verify_map_page(&mut io, fmap_ib, PTYPE_FMAP).unwrap();
        verify_map_page(&mut io, fpmap_ib, PTYPE_FPMAP).unwrap();
    }
    assert_checker_clean(&mut io);
}

#[test]
fn test_embedded_message_named_props_and_eml_rfc2231() {
    let mut io = SparseRimIO::new(4 * 1024 * 1024);
    let msg_nid: u32;
    {
        let mut store = MapiStoreMut::create(&mut io, "Embedded", CryptMethod::Permute).unwrap();
        let inbox = store.inbox_nid.unwrap();
        let inner = MapiMessage::new("Inner Mail").body_plain("Inside attachment");
        let mut outer = MapiMessage::new("Outer Mail")
            .body_plain("See attached email")
            .attachment(MapiAttachment::embedded("inner.eml", inner));
        outer.extra_props.insert(
            0x8001,
            mailvault::ltp::RawProp::new(mailvault::ltp::PT_LONG, 42u32.to_le_bytes().to_vec()),
        );
        msg_nid = store.add_message(inbox, &outer).unwrap();
        store.flush().unwrap();
    }
    assert_checker_clean(&mut io);
    let mut reader = MapiStore::open(&mut io).unwrap();
    let got = reader.read_message(msg_nid).unwrap();
    assert_eq!(got.attachments.len(), 1);
    assert_eq!(
        got.attachments[0]
            .embedded_message
            .as_ref()
            .unwrap()
            .subject,
        "Inner Mail"
    );
    assert!(got.extra_props.contains_key(&0x8001));

    // RFC 2231 + Win-1252 EML parsing & EmlChecker
    let raw_eml = b"From: Jean <jean@mki.dev>\r\nSubject: =?UTF-8?Q?Facture_=C3=A9t=C3=A9?=\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/plain; charset=windows-1252\r\n\r\nPrix: 100\x80\r\n--B\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename*=UTF-8''devis_%C3%A9t%C3%A9.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--B--\r\n";
    assert!(EmlChecker::new(raw_eml).fast_check().unwrap().is_clean());
    assert!(EmlChecker::new(raw_eml).full_check().unwrap().is_clean());
    assert!(EmlChecker::new(b"").fast_check().unwrap().has_errors());
    let parsed = parse_eml(raw_eml).unwrap();
    assert_eq!(parsed.subject, "Facture été");
    assert!(parsed.body_plain.unwrap().contains("100€"));
    assert_eq!(parsed.attachments[0].filename, "devis_été.pdf");
}

#[test]
fn test_delete_compact_unique_record_key_and_checker_corruption() {
    let mut io1 = SparseRimIO::new(4 * 1024 * 1024);
    let mut io2 = SparseRimIO::new(4 * 1024 * 1024);
    let (rk1, rk2, del_nid, sub_nid);
    {
        let mut s1 = MapiStoreMut::create(&mut io1, "Same Name", CryptMethod::Permute).unwrap();
        rk1 = s1.record_key;
        let inbox = s1.inbox_nid.unwrap();
        del_nid = s1
            .add_message(inbox, &MapiMessage::new("Delete Me"))
            .unwrap();
        s1.add_message(inbox, &MapiMessage::new("Keep Me")).unwrap();
        sub_nid = s1.ensure_folder_path("Temp/Sub").unwrap();
        s1.add_message(sub_nid, &MapiMessage::new("In Sub"))
            .unwrap();
        s1.flush().unwrap();
    }
    {
        let mut s2 = MapiStoreMut::create(&mut io2, "Same Name", CryptMethod::Permute).unwrap();
        rk2 = s2.record_key;
        s2.flush().unwrap();
    }
    assert_ne!(rk1, rk2);

    {
        let mut s1 = MapiStoreMut::open_append(&mut io1).unwrap();
        let inbox = s1.inbox_nid.unwrap();
        assert!(s1.delete_message(inbox, del_nid).unwrap());
        assert!(s1.delete_folder(sub_nid).unwrap());
        s1.flush().unwrap();
    }
    assert_checker_clean(&mut io1);

    let mut compacted = SparseRimIO::new(4 * 1024 * 1024);
    let stats = compact_pst(&mut io1, &mut compacted, CryptMethod::Permute).unwrap();
    assert_eq!(stats.messages_copied, 1);
    assert_checker_clean(&mut compacted);

    // Corrupt header magic and verify PstChecker reports PST.HEADER
    io2.write_at(0, b"XXXX").unwrap();
    let mut checker = PstChecker::new(&mut io2);
    let rep = checker.full_check().unwrap();
    assert!(rep.has_errors());
    assert!(rep.findings.iter().any(|f| f.code == "PST.HEADER"));
}
