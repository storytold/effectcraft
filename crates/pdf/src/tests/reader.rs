//! The shared object adapter preserves scalar references and bounds both tree and graph input.

use crate::{Error, parse};

fn incomplete_page(page: usize) -> Error {
    Error::Read(format!("cannot verify page {page} because the PDF page tree is incomplete"))
}

fn document(extra: &str, tail: &[(u32, u16, String)]) -> Vec<u8> {
    document_with_kids(extra, "[3 0 R]", tail)
}

fn document_with_kids(extra: &str, kids: &str, tail: &[(u32, u16, String)]) -> Vec<u8> {
    let content = "/GS gs 1 0 0 rg 0 0 20 10 re f";
    let mut objects = vec![
        (1, 0, format!("<< /Type /Catalog /Pages 2 0 R {extra} >>")),
        (2, 0, format!("<< /Type /Pages /Kids {kids} /Count 1 >>")),
        (3, 0, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20 10] /Resources << /ExtGState << /GS << /ca 5 7 R >> >> >> /Contents 4 0 R >>".into()),
        (4, 0, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len())),
        (5, 7, "0.25".into()),
    ];
    objects.extend_from_slice(tail);
    let mut data = b"%PDF-1.7\n".to_vec();
    let mut offsets = std::collections::BTreeMap::new();
    for (number, generation, value) in objects {
        offsets.insert(number, (data.len(), generation));
        data.extend_from_slice(format!("{number} {generation} obj\n{value}\nendobj\n").as_bytes());
    }
    let xref = data.len();
    let count = offsets.keys().last().copied().unwrap() + 1;
    data.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for number in 1..count {
        let entry = offsets.get(&number).map_or_else(|| "0000000000 65535 f \n".into(), |(offset, generation)| format!("{offset:010} {generation:05} n \n"));
        data.extend_from_slice(entry.as_bytes());
    }
    data.extend_from_slice(format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    data
}

#[test]
fn a_nonzero_generation_scalar_keeps_the_drawing_opacity() {
    let doc = parse(&document("", &[])).unwrap();
    assert!(doc.skipped.is_empty(), "{:?}", doc.skipped);
    let pixel = effectcraft_svg::rasterize(&doc, 20, 10, 1.0).get(10, 5);
    assert!((pixel[0] - 0.25).abs() < 0.001 && (pixel[3] - 0.25).abs() < 0.001, "{pixel:?}");
}

#[test]
fn a_long_cyclic_reference_graph_does_not_expand_recursively() {
    let objects: Vec<_> = (10..1010).map(|id| (id, 0, format!("<< /Next {} 0 R >>", if id == 1009 { 10 } else { id + 1 }))).collect();
    let plain = parse(&document("", &[])).unwrap();
    let cyclic = parse(&document("/Extra 10 0 R", &objects)).unwrap();
    assert_eq!(plain, cyclic);
}

#[test]
fn excessive_inline_nesting_omits_the_entire_optional_value_without_changing_the_art() {
    let extra = format!("/Extra {}0{}", "[".repeat(80), "]".repeat(80));
    let bytes = document(&extra, &[]);
    // The shared parser now recovers the enclosing dictionary without a truncated value.
    let file = crate::object::File::parse(&bytes).unwrap();
    assert!(!file.catalog().unwrap().contains_key("Extra"));
    assert_eq!(crate::page_count(&bytes), 1);
    assert_eq!(parse(&bytes).unwrap(), parse(&document("", &[])).unwrap());
}

#[test]
fn excessive_inline_nesting_in_required_pages_returns_an_error_instead_of_partial_art() {
    let fixture = |depth| {
        let kids = format!("[3 0 R {}0{}]", "[".repeat(depth), "]".repeat(depth));
        document_with_kids("", &kids, &[])
    };
    let shallow = fixture(1);
    assert_eq!(crate::page_count(&shallow), 1);
    assert_eq!(parse(&shallow).unwrap(), parse(&document("", &[])).unwrap());
    let bytes = fixture(80);
    assert_eq!(crate::page_count(&bytes), 0);
    assert_eq!(parse(&bytes), Err(incomplete_page(1)));
}

#[test]
fn a_damaged_page_branch_never_renumbers_the_remaining_pages() {
    // A saved page index must not silently select a different sibling.
    let branch = [(6, 0, "<< /Type /Pages /Parent 2 0 R /Count 1 >>".into())];
    for kids in ["[6 0 R 3 0 R 3 0 R]", "[7 0 R 3 0 R]"] {
        let bytes = document_with_kids("", kids, &branch);
        assert_eq!(crate::page_count(&bytes), 0);
        assert_eq!(crate::parse_page(&bytes, 1), Err(incomplete_page(2)));
    }
    // A gap cannot renumber earlier pages, even when more siblings follow.
    for kids in ["[3 0 R 6 0 R]", "[3 0 R 7 0 R]", "[3 0 R 6 0 R 3 0 R]", "[3 0 R 7 0 R 3 0 R]"] {
        let bytes = document_with_kids("", kids, &branch);
        assert_eq!(crate::page_count(&bytes), 1);
        let page = parse(&bytes).unwrap();
        assert_eq!(page.root, parse(&document("", &[])).unwrap().root);
        assert_eq!(crate::parse_page(&bytes, 1), Err(incomplete_page(2)));
    }
}

#[test]
fn a_page_tree_cutoff_preserves_only_the_known_prefix() {
    let mut objects = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
        (2, "<< /Type /Pages /Count 3 /Kids [3 0 R 5 0 R 4 0 R] /MediaBox [0 0 20 10] /Resources << >> >>".into(), None),
        (3, "<< /Type /Page /Parent 2 0 R /Contents 39 0 R >>".into(), None),
        (4, "<< /Type /Page /Parent 2 0 R >>".into(), None),
    ];
    for id in 5..38 {
        let parent = if id == 5 { 2 } else { id - 1 };
        objects.push((id, format!("<< /Type /Pages /Parent {parent} 0 R /Count 1 /Kids [{} 0 R] >>", id + 1), None));
    }
    objects.push((38, "<< /Type /Page /Parent 37 0 R >>".into(), None));
    objects.push((39, "<< >>".into(), Some(b"1 0 0 rg 0 0 20 10 re f".to_vec())));
    let bytes = crate::write::pdf(&objects, 1);
    assert_eq!(crate::page_count(&bytes), 1);
    for framing in [crate::Framing::Viewer, crate::Framing::Placed] {
        let first = crate::parse_page_framed(&bytes, 0, framing).unwrap();
        assert!(first.skipped.iter().any(|warning| warning.contains("page tree")), "{:?}", first.skipped);
        assert_eq!(effectcraft_svg::rasterize(&first, 20, 10, 1.0).get(10, 5), [1.0, 0.0, 0.0, 1.0]);
        for index in [1, 2] {
            assert_eq!(crate::parse_page_framed(&bytes, index, framing), Err(incomplete_page(index + 1)));
        }
    }
}

#[test]
fn a_branch_with_unreadable_kids_never_becomes_a_blank_page() {
    let deep = format!("{}0{}", "[".repeat(80), "]".repeat(80));
    for entry in [
        "/Count 2 /Kids 99 0 R",
        "/Kids 5 7 R",
        "/Kids 5",
        "/Type /Foo /Kids 5",
        &format!("/Type /Foo /Kids {deep}"),
        &format!("/Count 2 /Kids {deep}"),
        &format!("/K#69ds % children\n {deep}"),
    ] {
        let branch = [(6, 0, format!("<< /Parent 2 0 R {entry} >>"))];
        let before = document_with_kids("", "[6 0 R 3 0 R]", &branch);
        assert_eq!(crate::page_count(&before), 0, "{entry}");
        assert_eq!(parse(&before), Err(incomplete_page(1)));
        for kids in ["[3 0 R 6 0 R]", "[3 0 R 6 0 R 3 0 R]"] {
            let after = document_with_kids("", kids, &branch);
            assert_eq!(crate::page_count(&after), 1, "{entry}");
            assert_eq!(parse(&after).unwrap().root, parse(&document("", &[])).unwrap().root);
            assert_eq!(crate::parse_page(&after, 1), Err(incomplete_page(2)));
        }
    }
}

#[test]
fn an_untyped_leaf_survives_recovery_of_an_unrelated_entry() {
    let deep = format!("{}0{}", "[".repeat(80), "]".repeat(80));
    for extra in ["", "/Kids null"] {
        let leaf = format!(
            "<< /Parent 2 0 R /Count 2 /MediaBox [0 0 20 10] /Contents 4 0 R {extra}
                /Title (/Kids [fake]) % /Kids [comment]
                /Label /Kids /Metadata << /Kids [1] >> /Extra {deep} >>"
        );
        let bytes = document_with_kids("", "[6 0 R 3 0 R]", &[(6, 0, leaf)]);
        assert_eq!(crate::page_count(&bytes), 2);
        assert!(!parse(&bytes).unwrap().root.children.is_empty());
        assert_eq!(crate::parse_page(&bytes, 1).unwrap().root, parse(&document("", &[])).unwrap().root);
    }
}

fn object_stream(entries: &[(u32, &str)]) -> String {
    let (mut header, mut body) = (String::new(), String::new());
    for (number, value) in entries {
        header.push_str(&format!("{number} {} ", body.len()));
        body.push_str(value);
        body.push(' ');
    }
    let first = header.len();
    let content = header + &body;
    format!("<< /Type /ObjStm /N {} /First {first} /Length {} >>\nstream\n{content}\nendstream", entries.len(), content.len())
}

#[test]
fn duplicate_unreferenced_compressed_objects_do_not_block_repair() {
    let objects = vec![(20, 0, object_stream(&[(10, "<< /Value 1 >>"), (30, "null")])), (21, 0, object_stream(&[(30, "42")]))];
    let doc = parse(&document("/Missing 10 0 R", &objects)).unwrap();
    assert!(doc.skipped.iter().any(|warning| warning.contains("recovered PDF object from an object stream: 10 0")));
    assert!(matches!(parse(&document("/Missing 30 0 R", &objects)), Err(Error::Read(message)) if message.contains("ambiguous recovered object 30")));
}

#[test]
fn many_trailer_markers_with_unterminated_objects_do_not_rescan_the_file() {
    // The encryption pre-scan lexes after every `trailer` marker. Unbounded, each unterminated
    // string or dictionary here ran to the end of the file: about 10^11 bytes lexed (minutes),
    // against 2 × 10^8 within the window. The markers sit in an unreferenced stream, so the
    // file still opens as the plain document.
    let junk = "trailer(trailer<<".repeat(25_000) + &" ".repeat(2 << 20);
    let stream = (6, 0, format!("<< /Length {} >>\nstream\n{junk}\nendstream", junk.len()));
    let plain = parse(&document("", &[])).unwrap();
    assert_eq!(parse(&document("", &[stream])), Ok(plain));
}

#[test]
fn a_classic_trailer_with_an_encrypt_entry_is_refused() {
    let plain = String::from_utf8(document("", &[])).unwrap();
    let encrypted = plain.replace("/Root 1 0 R >>", "/Root 1 0 R /Encrypt 9 0 R >>");
    assert_ne!(encrypted, plain);
    // Object 9 does not exist: the trailer pre-scan refuses the file before the shared parser runs.
    assert_eq!(parse(encrypted.as_bytes()), Err(Error::Encrypted));
}

#[test]
fn a_trailer_with_a_long_id_fits_the_window() {
    // Two 128-byte file identifiers leave the trailer dictionary under 600 bytes, well inside the
    // 4 KiB pre-scan window, so /Encrypt after them is read there.
    let plain = String::from_utf8(document("", &[])).unwrap();
    let id = format!("<{}>", "0123456789ABCDEF".repeat(16));
    let with_id = plain.replace("/Root 1 0 R >>", &format!("/Root 1 0 R /ID [{id} {id}] >>"));
    let encrypted = plain.replace("/Root 1 0 R >>", &format!("/Root 1 0 R /ID [{id} {id}] /Encrypt 9 0 R >>"));
    let doc = parse(plain.as_bytes()).unwrap();
    assert_eq!(parse(with_id.as_bytes()), Ok(doc));
    assert_eq!(parse(encrypted.as_bytes()), Err(Error::Encrypted));
}

#[test]
fn an_encrypt_entry_past_the_trailer_window_is_refused() {
    // The filler pushes /Encrypt past the pre-scan's 4 KiB window. Object 9 does not exist, and the
    // shared parser reads /Encrypt only as a dictionary, so it alone would open the file.
    let plain = String::from_utf8(document("", &[])).unwrap();
    let filler = "x".repeat(8 * 1024);
    let long = plain.replace("/Root 1 0 R >>", &format!("/Root 1 0 R /Filler ({filler}) >>"));
    let encrypted = plain.replace("/Root 1 0 R >>", &format!("/Root 1 0 R /Filler ({filler}) /Encrypt 9 0 R >>"));
    let doc = parse(plain.as_bytes()).unwrap();
    assert_eq!(parse(long.as_bytes()), Ok(doc));
    assert_eq!(parse(encrypted.as_bytes()), Err(Error::Encrypted));
}

#[test]
fn an_escaped_encrypt_entry_past_the_trailer_window_is_refused() {
    // A name may write any byte as `#` and two hex digits, so these keys all read as /Encrypt and
    // the past-the-window fallback refuses them. The decoys decode to other names and still open.
    let plain = String::from_utf8(document("", &[])).unwrap();
    let doc = parse(plain.as_bytes()).unwrap();
    let filler = "x".repeat(8 * 1024);
    let trailer = |key: &str| plain.replace("/Root 1 0 R >>", &format!("/Root 1 0 R /Filler ({filler}) {key} 9 0 R >>"));
    for key in ["/Encr#79pt", "/#45#6E#63rypt", "/E#6e#63rypt"] {
        assert_eq!(parse(trailer(key).as_bytes()), Err(Error::Encrypted), "{key}");
    }
    for decoy in ["/Encrypted", "/Encr#7Apt"] {
        assert_eq!(parse(trailer(decoy).as_bytes()).as_ref(), Ok(&doc), "{decoy}");
    }
}

#[test]
fn a_hash_without_two_hex_digits_stays_in_a_name() {
    // `#` escapes a byte only before two hex digits. Otherwise it and what follows stay as written,
    // so none of these reads as `Encrypt`.
    let name = |token: &str| String::from_utf8(crate::object::name_bytes(token.as_bytes()).collect()).unwrap();
    assert_eq!(name("Encry#pt"), "Encry#pt");
    assert_eq!(name("Encrypt#"), "Encrypt#");
    assert_eq!(name("Encrypt#7"), "Encrypt#7");
}

#[test]
fn an_encrypt_entry_after_a_window_cut_before_the_trailer_dictionary_is_refused() {
    // The 4 KiB pre-scan window ends in the whitespace before the trailer dictionary (the lexer
    // returns nothing) or between the two `<` of its `<<` (the lexer reads a hex string).
    let plain = String::from_utf8(document("", &[])).unwrap();
    let doc = parse(plain.as_bytes()).unwrap();
    for pad in [4 * 1024, 4 * 1024 - 2] {
        let spaced = plain.replace("trailer\n<<", &format!("trailer\n{}<<", " ".repeat(pad)));
        let encrypted = spaced.replace("/Root 1 0 R >>", "/Root 1 0 R /Encrypt 9 0 R >>");
        assert_eq!(parse(spaced.as_bytes()).as_ref(), Ok(&doc));
        assert_eq!(parse(encrypted.as_bytes()), Err(Error::Encrypted));
    }
}

#[test]
fn a_key_cut_by_the_trailer_window_is_read_whole() {
    // Spaces put the 4 KiB pre-scan window's end inside a trailer key, `inside` bytes into it. The
    // `/Encrypt` of the decoy `/Encrypted` is not taken for the key, a real `/Encrypt` cut after
    // `/Encryp` is still refused, and one ending exactly at the window's end is read there.
    let plain = String::from_utf8(document("", &[])).unwrap();
    let doc = parse(plain.as_bytes()).unwrap();
    let window_end = plain.find("trailer").unwrap() + "trailer".len() + 4 * 1024;
    let key_at = plain.find("/Root 1 0 R >>").unwrap() + "/Root 1 0 R ".len();
    let trailer = |key: &str, inside: usize| {
        let file = plain.replace("/Root 1 0 R >>", &format!("/Root 1 0 R {}{key} 9 0 R >>", " ".repeat(window_end - inside - key_at)));
        assert!(file[window_end - inside..].starts_with(key), "{key}");
        file
    };
    assert_eq!(parse(trailer("/Encrypted", 8).as_bytes()).as_ref(), Ok(&doc));
    assert_eq!(parse(trailer("/Encrypt", 7).as_bytes()), Err(Error::Encrypted));
    assert_eq!(parse(trailer("/Encrypt", 8).as_bytes()), Err(Error::Encrypted));
}

#[test]
fn a_trailer_string_in_a_stream_does_not_refuse_a_later_encrypt_name() {
    // A `trailer` marker in an unreferenced stream opens a string or array that runs on past the
    // 4 KiB pre-scan window to an `Encrypt` name. The unbounded lexer read that object, not a
    // trailer dictionary, so the past-the-window fallback does not refuse the file either.
    let plain = parse(&document("", &[])).unwrap();
    for (open, key) in [("(", "/Encrypt"), ("[", "/Encr#79pt")] {
        let content = format!("trailer{open}{}{key} 9 0 R", "text ".repeat(1024));
        let stream = (6, 0, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
        assert_eq!(parse(&document("", &[stream])).as_ref(), Ok(&plain), "{open}");
    }
}

#[test]
fn an_empty_branch_after_the_page_limit_drops_no_page() {
    let prefix = "3 0 R ".repeat(10_001);
    for (last, truncated) in [("6 0 R", false), ("3 0 R", true), ("7 0 R", true)] {
        let branches = [(6, 0, "<< /Type /Pages /Kids [] /Count 0 >>".into()), (7, 0, "<< /Type /Page /Kids [] >>".into())];
        let bytes = document_with_kids("", &format!("[{prefix}{last}]"), &branches);
        let file = crate::read::open(&bytes).unwrap();
        let tree = crate::page::page_tree(&file);
        assert_eq!(tree.pages.len(), 10_001);
        assert_eq!(tree.truncated, truncated, "{last}");
    }
}

#[test]
fn repeated_empty_branches_cannot_bypass_the_page_tree_work_limit() {
    let mut nodes = vec![(23, 0, "<< /Type /Pages /Kids [] /Count 0 >>".to_owned())];
    for id in 6..23 {
        let next = id + 1;
        nodes.push((id, 0, format!("<< /Type /Pages /Kids [{next} 0 R {next} 0 R] /Count 0 >>")));
    }
    for count in [1, 10_001] {
        let kids = format!("[{}6 0 R]", "3 0 R ".repeat(count));
        let bytes = document_with_kids("", &kids, &nodes);
        let file = crate::read::open(&bytes).unwrap();
        let tree = crate::page::page_tree(&file);
        assert_eq!(tree.pages.len(), count);
        assert!(tree.truncated);
    }
}
