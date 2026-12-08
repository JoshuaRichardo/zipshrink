use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};

use zipshrink::storage::{platform, punch_aligned};

const MIB: u64 = 1024 * 1024;

#[test]
fn punch_aligned_frees_prefix_and_keeps_length() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    let s = platform();

    if !s.supports_sparse(&path).unwrap() {
        // Visible with `cargo test -- --nocapture`.
        eprintln!(
            "SKIPPED punch_aligned_frees_prefix_and_keeps_length: filesystem at {} does not support hole punching",
            dir.path().display()
        );
        return;
    }

    let mut f = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
    let total = 8 * MIB;
    let chunk: Vec<u8> = (0..MIB).map(|i| (i % 251) as u8 + 1).collect();
    for _ in 0..8 {
        f.write_all(&chunk).unwrap();
    }
    f.sync_all().unwrap();
    // The engine always works on a closed, flushed file that it reopens, so
    // mirror that: marking a file sparse through the still-dirty handle that
    // wrote it frees nothing on NTFS (seen on the first Windows CI run).
    drop(f);
    let mut f = OpenOptions::new().read(true).write(true).open(&path).unwrap();

    s.prepare(&f).unwrap();
    let unit = s.alloc_unit(&f).unwrap();
    let before = s.allocated(&f).unwrap();

    let aligned = punch_aligned(s.as_ref(), &f, 4 * MIB + 100).unwrap();
    f.sync_all().unwrap();

    assert_eq!(aligned % unit, 0, "return value must be a multiple of alloc_unit");
    assert!(aligned <= 4 * MIB + 100 && aligned + unit > 4 * MIB + 100);
    assert_eq!(f.metadata().unwrap().len(), total, "file length must not change");

    let after = s.allocated(&f).unwrap();
    let fresh = {
        let g = OpenOptions::new().read(true).open(&path).unwrap();
        s.allocated(&g).unwrap()
    };
    assert!(
        before.saturating_sub(after) >= aligned - unit,
        "allocated dropped by {} bytes, expected at least {} \
         (before={before}, after={after}, after via fresh handle={fresh}, unit={unit}, path={})",
        before.saturating_sub(after),
        aligned - unit,
        path.display()
    );

    let mut buf = vec![0u8; total as usize];
    f.seek(SeekFrom::Start(0)).unwrap();
    f.read_exact(&mut buf).unwrap();
    assert!(buf[..aligned as usize].iter().all(|&b| b == 0), "punched range must read as zeros");
    for (i, &b) in buf.iter().enumerate().skip(aligned as usize) {
        let expected = ((i as u64 % MIB) % 251) as u8 + 1;
        assert_eq!(b, expected, "byte {i} after aligned must be intact");
    }
}
