use std::io::{Read, Seek};
use zip::ZipArchive;

pub const MAX_ENTRY: u64 = 64 << 20;

/// Reads every file entry in memory, one at a time. Nothing is extracted to disk. Returns the names that were too big.
pub fn each<R: Read + Seek>(src: R, mut f: impl FnMut(&str, &[u8])) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut z = ZipArchive::new(src)?;
    if z.has_overlapping_files()? { return Err("overlapping entries".into()); }
    let mut skipped = vec![];
    for i in 0..z.len() {
        let e = z.by_index(i)?;
        if !e.is_file() { continue; }
        let name = e.name()?.into_owned();
        let mut b = Vec::new();
        // Trust the bytes that come out, not the size the header claims.
        e.take(MAX_ENTRY + 1).read_to_end(&mut b)?;
        if b.len() as u64 > MAX_ENTRY { skipped.push(name) } else { f(&name, &b) }
    }
    Ok(skipped)
}
