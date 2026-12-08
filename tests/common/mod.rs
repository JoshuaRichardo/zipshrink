#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

/// Small deterministic PRNG (xorshift64*), so fixtures need no `rand` dependency.
pub struct Prng(u64);

impl Prng {
    pub fn new(seed: u64) -> Self {
        Prng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next_u64() as u8).collect()
    }
}

pub enum Item {
    Dir(&'static str),
    File(String, Vec<u8>, CompressionMethod),
}

pub fn file(name: &str, data: Vec<u8>, m: CompressionMethod) -> Item {
    Item::File(name.to_string(), data, m)
}

pub fn write_zip(path: &Path, items: &[Item]) {
    let f = fs::File::create(path).unwrap();
    let mut w = zip::ZipWriter::new(f);
    for it in items {
        match it {
            Item::Dir(name) => {
                w.add_directory(*name, SimpleFileOptions::default()).unwrap();
            }
            Item::File(name, data, m) => {
                let o = SimpleFileOptions::default().compression_method(*m);
                w.start_file(name.as_str(), o).unwrap();
                w.write_all(data).unwrap();
            }
        }
    }
    w.finish().unwrap().sync_all().unwrap();
}

/// Marker embedded in the STORED middle entry of [`standard_items`], so tests
/// can locate (and corrupt) its data inside the zip.
pub const MARKER: &[u8] = b"<<ZIPSHRINK-MIDDLE-MARKER>>";

/// A mix of STORED and DEFLATE files, directories, an empty file, and a file
/// whose parent directory entry comes after it. `first.bin` is larger than
/// NTFS's 64 KiB sparse unit, so the prefix released after entries 0..3 frees
/// real space on Windows too (not just on 4 KiB ext4 blocks). Item order is
/// relied on by tests (indices 2, 4 and 9).
pub fn standard_items() -> Vec<Item> {
    let mut r = Prng::new(42);
    let mut middle = r.bytes(9000);
    middle[4000..4000 + MARKER.len()].copy_from_slice(MARKER);
    let compressible: Vec<u8> = (0..30_000u32).map(|i| b"abcdefgh"[(i % 8) as usize]).collect();
    vec![
        file("first.bin", r.bytes(FIRST_LEN), CompressionMethod::Stored),
        Item::Dir("docs/"),
        file("docs/readme.txt", compressible, CompressionMethod::Deflated),
        file("docs/random.dat", r.bytes(16_384), CompressionMethod::Deflated),
        file("middle.bin", middle, CompressionMethod::Stored),
        file("empty.txt", Vec::new(), CompressionMethod::Stored),
        file("late/child.bin", r.bytes(12_000), CompressionMethod::Deflated),
        Item::Dir("late/"),
        Item::Dir("emptydir/"),
        file("last.bin", r.bytes(25_000), CompressionMethod::Stored),
    ]
}

pub const STANDARD_ENTRIES: usize = 10;

/// Size of `first.bin`: more than one 64 KiB unit (see [`standard_items`]).
pub const FIRST_LEN: usize = 70_000;

/// Expected tree: relative path ('/'-separated) -> Some(contents) for files, None for dirs.
pub fn expected_tree(items: &[Item]) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut m = BTreeMap::new();
    for it in items {
        match it {
            Item::Dir(n) => {
                m.insert(n.trim_end_matches('/').to_string(), None);
            }
            Item::File(n, d, _) => {
                let mut acc = String::new();
                let parts: Vec<&str> = n.split('/').collect();
                for p in &parts[..parts.len() - 1] {
                    if !acc.is_empty() {
                        acc.push('/');
                    }
                    acc.push_str(p);
                    m.insert(acc.clone(), None);
                }
                m.insert(n.clone(), Some(d.clone()));
            }
        }
    }
    m
}

pub fn read_tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, m: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if e.file_type().unwrap().is_dir() {
                m.insert(rel, None);
                walk(root, &p, m);
            } else {
                m.insert(rel, Some(fs::read(&p).unwrap()));
            }
        }
    }
    let mut m = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut m);
    }
    m
}

/// Paths (relative) of leftover `*.zipshrink-part` files under `root`.
pub fn part_files(root: &Path) -> Vec<String> {
    read_tree(root).into_keys().filter(|k| k.ends_with(".zipshrink-part")).collect()
}

/// True if the filesystem at `dir` supports hole punching; otherwise prints a
/// SKIPPED line for `test` (visible with `--nocapture`).
pub fn sparse_ok(dir: &Path, test: &str) -> bool {
    let ok = zipshrink::storage::platform().supports_sparse(dir).unwrap();
    if !ok {
        eprintln!("SKIPPED {test}: filesystem at {} does not support hole punching", dir.display());
    }
    ok
}
