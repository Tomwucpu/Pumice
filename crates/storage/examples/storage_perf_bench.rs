//! Pumice 存储层轻量性能基准（SHA-256、草稿写入与归档写放大门禁）。
//!
//! 运行方式：`cargo run --release --locked -p pumice-storage --example perf_bench`

use std::{
    fs,
    hint::black_box,
    time::{Duration, Instant},
};

use pumice_storage::{Draft, Store, digest, disk_hash, write_document};

fn median_ms(samples: &mut [Duration]) -> f64 {
    samples.sort();
    samples[samples.len() / 2].as_secs_f64() * 1000.0
}

fn bench_median<R>(iters: usize, mut f: impl FnMut() -> R) -> f64 {
    let _ = black_box(f());
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        let out = f();
        black_box(out);
        times.push(t0.elapsed());
    }
    median_ms(&mut times)
}

fn build_payload(target_bytes: usize) -> String {
    let chunk = "## 性能测试段落\n这是一段包含 **中文**、\"引号\"、\\转义\\ 与换行符的持久化草稿测试文本。\n\n";
    let mut out = String::with_capacity(target_bytes + chunk.len());
    while out.len() < target_bytes {
        out.push_str(chunk);
    }
    out
}

fn bench_size(label: &str, size: usize) {
    let payload = build_payload(size);
    let tmp = tempfile::tempdir().expect("创建临时基准目录失败");
    let store = Store::from_root(tmp.path().to_path_buf());
    let doc_path = tmp.path().join("sample.md");
    fs::write(&doc_path, payload.as_bytes()).expect("写入测试文档失败");

    let t_digest = bench_median(9, || digest(payload.as_bytes()));
    let t_disk_hash = bench_median(7, || disk_hash(&doc_path).unwrap());

    let draft = Draft {
        path: Some(doc_path.clone()),
        bom: false,
        disk_hash: Some(digest(payload.as_bytes())),
        source: payload.clone(),
        content_file: None,
        pictures: Vec::new(),
        caret: payload.len() / 2,
    };

    let t_draft_and_archive = bench_median(5, || {
        store
            .save_tab_draft_with_archive(1, 1, &draft, "2026-12-29 sample 120000.md")
            .unwrap();
    });

    let mut total_draft_bytes = 0u64;
    if let Ok(entries) = fs::read_dir(tmp.path().join("drafts")) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                total_draft_bytes += meta.len();
            }
        }
    }

    let mut expected = disk_hash(&doc_path).unwrap();
    let t_write_doc = bench_median(5, || {
        let next = write_document(&doc_path, &payload, false, expected).unwrap();
        expected = Some(next);
        next
    });

    println!(
        "\n=== {label} ({:.1} KiB) ===",
        payload.len() as f64 / 1024.0
    );
    println!("  digest (内存 SHA-256)           : {t_digest:8.2} ms");
    println!("  disk_hash (读盘 SHA-256)        : {t_disk_hash:8.2} ms");
    println!("  save_tab_draft + archive        : {t_draft_and_archive:8.2} ms");
    println!(
        "  drafts/ 磁盘落盘体积            : {:.1} KiB ({:.2}x 源文)",
        total_draft_bytes as f64 / 1024.0,
        total_draft_bytes as f64 / payload.len() as f64
    );
    println!("  write_document (含校验与落盘)   : {t_write_doc:8.2} ms");
}

fn main() {
    bench_size("1 MiB 持久化基准", 1024 * 1024);
    bench_size("2.5 MiB 持久化基准", 2560 * 1024);
}
