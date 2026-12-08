//! Crash at every hook step (and at pairs of steps), then resume; plus the
//! peak-space bound while punching.

mod common;

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use common::*;
use zip::CompressionMethod;
use zipshrink::engine::{run, EngineError, Options, Report, Step};
use zipshrink::journal::{journal_path, Journal};
use zipshrink::storage::platform;

const KIB: usize = 1024;

/// Incompressible STORED entries (≥ 2 MiB total) plus a directory and an empty file.
/// The largest entry directly follows a large one (no dir/tiny entry between),
/// so a punch that lags one entry behind pushes the peak past the bound; the
/// last file is large, so never releasing the last entry is visible too.
fn stored_items() -> Vec<Item> {
    let mut r = Prng::new(7);
    vec![
        file("a.bin", r.bytes(700 * KIB), CompressionMethod::Stored),
        file("d/b.bin", r.bytes(1024 * KIB + 123), CompressionMethod::Stored),
        file("empty.bin", Vec::new(), CompressionMethod::Stored),
        file("small.bin", r.bytes(5000), CompressionMethod::Stored),
        Item::Dir("d/"),
        file("c.bin", r.bytes(450 * KIB + 7), CompressionMethod::Stored),
    ]
}

/// The STORED set interleaved with DEFLATE entries (compressible and random),
/// an explicit directory, and a file whose parent directory entry comes later.
fn mixed_items() -> Vec<Item> {
    let mut r = Prng::new(11);
    let text: Vec<u8> = (0..200_000u32).map(|i| b"zipshrink "[(i % 10) as usize]).collect();
    let mut items = stored_items();
    items.insert(1, file("t/text.txt", text, CompressionMethod::Deflated));
    items.insert(3, file("rnd.dfl", r.bytes(300 * KIB), CompressionMethod::Deflated));
    items.push(file("late/child.bin", r.bytes(40 * KIB), CompressionMethod::Deflated));
    items.push(Item::Dir("late/"));
    items.push(Item::Dir("emptydir/"));
    items
}

/// Zip name -> Some(bytes) for files, None for directories.
fn item_map(items: &[Item]) -> HashMap<String, Option<Vec<u8>>> {
    items
        .iter()
        .map(|it| match it {
            Item::Dir(n) => (n.to_string(), None),
            Item::File(n, d, _) => (n.clone(), Some(d.clone())),
        })
        .collect()
}

fn zip_bytes(items: &[Item]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("src.zip");
    write_zip(&p, items);
    fs::read(&p).unwrap()
}

/// A fresh directory holding a copy of the zip and an (absent) destination.
struct Work {
    dir: tempfile::TempDir,
    opts: Options,
}

fn fresh(zip: &[u8]) -> Work {
    let dir = tempfile::tempdir().unwrap();
    let zp = dir.path().join("in.zip");
    fs::write(&zp, zip).unwrap();
    let opts = Options { zip: zp, dest: dir.path().join("out"), overwrite: false };
    Work { dir, opts }
}

/// Runs with a hook that fails at its `n`-th call (0-based) with a unique error.
/// Returns the result, the injected message and the number of hook calls seen.
fn run_crash_at(o: &Options, n: Option<usize>) -> (Result<Report, EngineError>, String, usize) {
    let st = platform();
    let msg = format!("simulated crash at hook call {n:?}");
    let mut calls = 0usize;
    let res = run(o, st.as_ref(), &mut |_s| {
        let k = calls;
        calls += 1;
        if Some(k) == n {
            Err(io::Error::other(msg.clone()))
        } else {
            Ok(())
        }
    });
    (res, msg, calls)
}

fn assert_injected(res: Result<Report, EngineError>, msg: &str, ctx: &str) {
    match res {
        Err(EngineError::Io(e)) if e.to_string() == msg => {}
        other => panic!("{ctx}: expected the injected error {msg:?}, got {other:?}"),
    }
}

/// The invariant at a crash point. Returns the number of steps a resume will
/// perform (5 per unfinished entry).
fn check_invariant(w: &Work, original: &[u8], items: &HashMap<String, Option<Vec<u8>>>, ctx: &str) -> usize {
    let zip_now = fs::read(&w.opts.zip).unwrap_or_else(|e| panic!("{ctx}: zip must still exist: {e}"));
    assert_eq!(zip_now.len(), original.len(), "{ctx}: zip length changed");
    // The engine saves the journal before its first hook call, so after any
    // injected crash a journal exists; the `None` arm is a defensive fallback.
    let Some(j) = Journal::load(&journal_path(&w.opts.zip)).unwrap() else {
        // No journal: nothing may have been touched.
        assert!(zip_now == original, "{ctx}: zip modified without a journal");
        return 5 * items.len();
    };
    assert!(j.next_index <= j.entries.len(), "{ctx}: next_index out of range");
    // Every finished entry is safely in place with correct contents.
    for e in &j.entries[..j.next_index] {
        let p = w.opts.dest.join(&e.name);
        match &items[&e.name] {
            None => assert!(p.is_dir(), "{ctx}: finished dir {} missing", e.name),
            Some(data) => {
                let got = fs::read(&p).unwrap_or_else(|err| panic!("{ctx}: finished {} missing: {err}", e.name));
                assert!(&got == data, "{ctx}: finished {} has wrong bytes", e.name);
                assert_eq!(crc32fast::hash(&got), e.crc32, "{ctx}: CRC of {}", e.name);
            }
        }
    }
    // Everything an unfinished entry (or the central directory) needs is untouched.
    let b = match j.entries.get(j.next_index) {
        Some(e) => e.header_start,
        None => j.punched_to,
    } as usize;
    assert!(b <= original.len(), "{ctx}: bad region start {b}");
    if let Some(off) = (b..original.len()).find(|&k| zip_now[k] != original[k]) {
        panic!(
            "{ctx}: unfinished region modified at byte {off} (region starts at {b}, next_index {}, punched_to {})",
            j.next_index, j.punched_to
        );
    }
    5 * (j.entries.len() - j.next_index)
}

fn assert_completed(w: &Work, reference: &std::collections::BTreeMap<String, Option<Vec<u8>>>, ctx: &str) {
    assert!(read_tree(&w.opts.dest) == *reference, "{ctx}: output tree differs from reference");
    assert!(part_files(w.dir.path()).is_empty(), "{ctx}: leftover part files {:?}", part_files(w.dir.path()));
    assert!(!w.opts.zip.exists(), "{ctx}: zip must be deleted");
    assert!(!journal_path(&w.opts.zip).exists(), "{ctx}: journal must be deleted");
}

#[test]
fn crash_at_every_step_then_resume() {
    let items = mixed_items();
    let map = item_map(&items);
    let original = zip_bytes(&items);
    assert!(original.len() >= 2 * 1024 * KIB, "fixture must be ≥ 2 MiB, is {}", original.len());

    let w = fresh(&original);
    if !sparse_ok(w.dir.path(), "crash_at_every_step_then_resume") {
        return;
    }
    let (res, _, s) = run_crash_at(&w.opts, None);
    let rep = res.unwrap();
    assert!(rep.reclaimed_bytes > 0);
    assert_eq!(s, 5 * items.len(), "5 hook calls per entry");
    let reference = read_tree(&w.opts.dest);
    assert!(reference == expected_tree(&items), "reference run produced the wrong tree");
    assert_completed(&w, &reference, "reference");
    drop(w);

    // Single crash at every hook call, then resume.
    let mut resume_steps = Vec::with_capacity(s);
    for n in 0..s {
        let ctx = format!("crash at n={n}");
        let w = fresh(&original);
        let (res, msg, _) = run_crash_at(&w.opts, Some(n));
        assert_injected(res, &msg, &ctx);
        let left = check_invariant(&w, &original, &map, &ctx);
        resume_steps.push(left);
        let (res, _, calls) = run_crash_at(&w.opts, None);
        let rep = res.unwrap_or_else(|e| panic!("{ctx}: resume failed: {e}"));
        assert!(rep.resumed, "{ctx}: resume must report resumed");
        assert_eq!(calls, left, "{ctx}: resume performed an unexpected number of steps");
        assert_completed(&w, &reference, &ctx);
    }

    // Two crashes in a row (n, then m during the first resume), then a final resume.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    // Edges: the first and the last crash point that leaves work to resume.
    let last_n = (0..s).rev().find(|&n| resume_steps[n] > 0).unwrap();
    for n in [0, last_n] {
        pairs.push((n, 0));
        pairs.push((n, resume_steps[n] - 1));
    }
    let mut r = Prng::new(2026);
    while pairs.len() < 64 {
        let n = (r.next_u64() % s as u64) as usize;
        let left = resume_steps[n];
        if left == 0 {
            continue;
        }
        let m = (r.next_u64() % left as u64) as usize;
        if !pairs.contains(&(n, m)) {
            pairs.push((n, m));
        }
    }
    for &(n, m) in &pairs {
        let ctx = format!("crash at n={n} then m={m}");
        let w = fresh(&original);
        let (res, msg, _) = run_crash_at(&w.opts, Some(n));
        assert_injected(res, &msg, &ctx);
        check_invariant(&w, &original, &map, &ctx);
        let (res, msg, _) = run_crash_at(&w.opts, Some(m));
        assert_injected(res, &msg, &ctx);
        let left = check_invariant(&w, &original, &map, &ctx);
        let (res, _, calls) = run_crash_at(&w.opts, None);
        let rep = res.unwrap_or_else(|e| panic!("{ctx}: final resume failed: {e}"));
        assert!(rep.resumed, "{ctx}: final resume must report resumed");
        assert_eq!(calls, left, "{ctx}: final resume step count");
        assert_completed(&w, &reference, &ctx);
    }
    eprintln!(
        "crash_at_every_step_then_resume: entries={}, zip_len={}, S={s}, single crashes={s}, double-crash pairs={}",
        items.len(),
        original.len(),
        pairs.len()
    );
}

#[test]
fn peak_space_bound() {
    let items = stored_items();
    let original = zip_bytes(&items);
    let w = fresh(&original);
    if !sparse_ok(w.dir.path(), "peak_space_bound") {
        return;
    }
    let st = platform();
    let zip_len = original.len() as u64;

    // (header_start, uncompressed size) in header_start order (the order the
    // engine processes), and the central directory start.
    let (sizes, cd_start) = {
        let mut a = zip::ZipArchive::new(fs::File::open(&w.opts.zip).unwrap()).unwrap();
        let mut v: Vec<(u64, u64)> = (0..a.len())
            .map(|i| {
                let z = a.by_index(i).unwrap();
                (z.header_start(), z.size())
            })
            .collect();
        v.sort();
        (v, a.central_directory_start())
    };
    // upto_i: everything entry i (and earlier) needed; released after Punched(i).
    let upto = |i: usize| sizes.get(i + 1).map_or(cd_start, |s| s.0);
    let largest = sizes.iter().map(|s| s.1).max().unwrap();
    let zf = fs::File::open(&w.opts.zip).unwrap();
    let unit = st.alloc_unit(&zf).unwrap();
    let aligned = |x: u64| x - x % unit;
    let alloc_at_start = st.allocated(&zf).unwrap();
    // Margin assumptions: allocated() is st_blocks*512 and the filesystem
    // allocates exactly the written blocks (ext4/tmpfs). Filesystems that
    // preallocate or use bigger clusters (XFS speculative preallocation, ZFS
    // records, ext4 bigalloc) may need more slack than 2 units here and in
    // the per-Punched check below.
    let bound = zip_len + largest + 2 * unit;

    let mut samples: Vec<(Step, u64, u64)> = Vec::new(); // (step, allocated(zip), output)
    let rep = run(&w.opts, st.as_ref(), &mut |s| {
        // Spec: measure at every Punched(i). Extracted(i) is added because the
        // peak (entry i fully extracted, its zip bytes not yet released) is there.
        let (Step::Extracted(i) | Step::Punched(i)) = s else {
            return Ok(());
        };
        let output: u64 = sizes[..=i].iter().map(|s| s.1).sum();
        let alloc = st.allocated(&zf)?;
        samples.push((s, alloc, output));
        Ok(())
    })
    .unwrap();
    drop(zf);

    assert_eq!(samples.iter().filter(|s| matches!(s.0, Step::Punched(_))).count(), items.len());
    for &(s, alloc, output) in &samples {
        // Completeness: after Punched(i) the zip holds at most what is still
        // needed, i.e. nothing below aligned(upto_i) (plus one unit of slack).
        if let Step::Punched(i) = s {
            let max = (alloc_at_start - aligned(upto(i))) + unit;
            assert!(
                alloc <= max,
                "{s:?}: allocated(zip)={alloc} > {max} = alloc_at_start {alloc_at_start} \
                 - aligned(upto_{i}={}) + unit; zip released too little or too late",
                upto(i)
            );
        }
        assert!(
            alloc + output <= bound,
            "{s:?}: allocated(zip)={alloc} + output={output} = {} exceeds bound {bound} \
             (zip_len={zip_len}, largest={largest}, unit={unit})",
            alloc + output
        );
    }
    assert!(rep.reclaimed_bytes > 0, "nothing reclaimed");
    assert!(
        rep.reclaimed_bytes >= aligned(cd_start),
        "reclaimed {} < aligned central directory start {} (cd_start={cd_start})",
        rep.reclaimed_bytes,
        aligned(cd_start)
    );
    assert_eq!(rep.reclaimed_bytes % unit, 0, "reclaimed must be whole allocation units");
    assert!(rep.reclaimed_bytes <= zip_len);
    let &(_, last_alloc, _) = samples.last().unwrap();
    let total = last_alloc + rep.reclaimed_bytes;
    assert!(
        total + 2 * unit >= zip_len && total <= zip_len + 2 * unit,
        "allocated at end ({last_alloc}) + reclaimed ({}) should be ≈ zip_len ({zip_len})",
        rep.reclaimed_bytes
    );
    let peak = samples.iter().map(|s| s.1 + s.2).max().unwrap();
    eprintln!(
        "peak_space_bound: zip_len={zip_len}, largest={largest}, unit={unit}, bound={bound}, \
         peak={peak}, reclaimed={}",
        rep.reclaimed_bytes
    );
    assert!(!Path::new(&w.opts.zip).exists());
}
