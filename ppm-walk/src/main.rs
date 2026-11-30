use ppm_walk::{build, Build};
use std::{fs, io::Write, path::Path, time::Instant};
fn peak_rss_mb() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find(|l| l.starts_with("VmHWM:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|kb| kb.parse::<u64>().ok())
        .map(|kb| (kb + 512) / 1024)
        .unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--version") {
        println!("ppm-walk {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let pos = args
        .iter()
        .position(|a| a == "__file_index_walk__")
        .expect("sentinel");
    let req: serde_json::Value = serde_json::from_str(&args[pos + 1]).expect("request");
    let started = Instant::now();
    let root = Path::new(req["rootPath"].as_str().unwrap());
    let Build {
        json,
        gzip,
        compact: compact_bytes,
        count,
        large,
        truncated,
    } = build(root, &req);
    let header = serde_json::json!({
        "ok": true, "hash": "", "count": count,
        "walkMs": started.elapsed().as_secs_f64() * 1000.0,
        "large": large, "truncated": truncated,
        "jsonBytes": json.len(), "gzipBytes": gzip.len(), "compactBytes": compact_bytes.len(),
        "peakRssMB": peak_rss_mb(),
    });
    let mut out = std::io::stdout().lock();
    out.write_all(format!("{header}\n").as_bytes()).unwrap();
    out.write_all(&json).unwrap();
    out.write_all(&gzip).unwrap();
    out.write_all(&compact_bytes).unwrap();
    out.flush().unwrap();
}
