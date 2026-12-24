use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

#[test]
fn reads_entries_and_stops_a_bomb() {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let o = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    w.add_directory("Inbox/", o).unwrap();
    w.start_file("Inbox/1.eml", o).unwrap();
    w.write_all(b"Subject: x\r\n\r\nhi").unwrap();
    w.start_file("Inbox/bomb.eml", o).unwrap();
    let mb = vec![0u8; 1 << 20];
    for _ in 0..65 { w.write_all(&mb).unwrap(); }
    let z = w.finish().unwrap();
    assert!(z.get_ref().len() < 1 << 20);
    let mut seen = vec![];
    let skipped = live::export_zip::each(z, |n, b| seen.push((n.to_owned(), b.to_vec()))).unwrap();
    assert_eq!(seen, [("Inbox/1.eml".to_owned(), b"Subject: x\r\n\r\nhi".to_vec())]);
    assert_eq!(skipped, ["Inbox/bomb.eml"]);
}
