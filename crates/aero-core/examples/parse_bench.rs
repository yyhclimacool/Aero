//! Snapshot parsing and bounded local parsing only; excludes apply/layout/GUI.
//! cargo run --locked -p aero-core --example parse_bench
use aero_core::{Document, Edit};
use std::{hint::black_box, time::Instant};

fn main() {
    println!("bytes,construct_ms,full_parse_p50_ms,full_parse_p95_ms,edit_local_p50_us,edit_local_p95_us");
    for mib in [1, 10] {
        let probe = "输入延迟 probe · Render 中文 é 👨‍👩‍👧‍👦 · END";
        let paragraph = "中文 rust hello ".repeat(40) + "\n\n";
        let source = format!("{probe}\n\n{}", paragraph.repeat(mib * 1024 * 1024 / paragraph.len()));
        let started = Instant::now();
        let mut doc = Document::from_text(&source);
        let construct_ms = started.elapsed().as_secs_f64() * 1000.;
        let mut full = Vec::new();
        let mut local = Vec::new();
        for iteration in 0..12 {
            let snapshot = doc.snapshot();
            let started = Instant::now();
            black_box(snapshot.parse());
            let before = started.elapsed().as_secs_f64() * 1000.;
            let started = Instant::now();
            doc.edit(Edit::insert(probe.len(), "中")).unwrap();
            assert!(doc.try_reparse_local(64 * 1024));
            let after = started.elapsed().as_secs_f64() * 1e6;
            doc.undo();
            doc.reparse();
            if iteration >= 2 {
                full.push(before);
                local.push(after);
            }
        }
        full.sort_by(f64::total_cmp);
        local.sort_by(f64::total_cmp);
        println!(
            "{},{construct_ms:.2},{:.2},{:.2},{:.2},{:.2}",
            source.len(),
            full[5],
            full[9],
            local[5],
            local[9]
        );
    }
}
