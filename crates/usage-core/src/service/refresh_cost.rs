use crate::model::{QuotaSnapshot, StoredUsageEvent, TokenBreakdown, instant};
use crate::service::{RefreshReason, UsageService};
use crate::store::Store;
use crate::sync::{SyncConfig, SyncDevice, SyncEngine, SyncPlatform};
use std::{fs, hint::black_box, io::Write, time::Instant};
const NOW: f64 = 1704110400.;
#[test]
#[ignore = "run with cargo test --release -p usage-core --lib warm_refresh_cost -- --ignored --nocapture"]
fn warm_refresh_cost() {
    for n in [1000_usize, 50000] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("sessions")).unwrap();
        let db = root.join("synthetic.sqlite");
        let wal = root.join("synthetic.sqlite-wal");
        {
            let mut store = Store::open(&db).unwrap();
            let rows = (0..n)
                .map(|i| {
                    let t = NOW - 1. - (i * 80) as f64;
                    StoredUsageEvent {
                        signature: (i as u64).to_be_bytes().repeat(4),
                        occurred_at: t,
                        local_day: instant(t).unwrap().date_naive(),
                        usage: TokenBreakdown {
                            input_tokens: 12,
                            cached_input_tokens: 2,
                            output_tokens: 3,
                        },
                        model: Some(format!("synthetic-model-{}", i % 3)),
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(store.insert(&rows).unwrap(), n);
            store
                .save_quota(&QuotaSnapshot {
                    limit_id: "codex".into(),
                    used_percent: 25.,
                    window_duration_minutes: 10080,
                    starts_at: NOW - 86400.,
                    resets_at: NOW + 518400.,
                    fetched_at: NOW - 30.,
                })
                .unwrap();
        }
        let mut svc = UsageService::open(&db, root.join("profile"), Some(root.to_owned())).unwrap();
        let device = SyncDevice::new("local", SyncPlatform::Macos).unwrap();
        let placeholder = device.id.clone();
        let cfg = SyncConfig::new("http://127.0.0.1", device).unwrap();
        let mut engine = SyncEngine::open(&root.join("isolated-cache"), cfg, placeholder).unwrap();
        let mut remote = engine.remote_snapshot(&svc.local_usage(NOW).unwrap());
        let mut results = vec![];
        let mut wal_start = 0;
        for i in 0..12 {
            let a = Instant::now();
            let mut preview = None;
            let final_view = svc
                .refresh(RefreshReason::SessionsChanged, NOW, |v| {
                    preview = Some(v);
                })
                .unwrap();
            let b = Instant::now();
            let data = svc.local_usage(NOW).unwrap();
            let c = Instant::now();
            let view = remote.presentation(&data);
            let d = Instant::now();
            assert_eq!(data.events.len(), n);
            assert_eq!(
                final_view.today.displayed_tokens,
                view.snapshot.today.displayed_tokens
            );
            assert!(!svc.has_server());
            black_box((final_view, preview, view, data));
            if i == 1 {
                wal_start = fs::metadata(&wal).unwrap().len();
            }
            if i >= 2 {
                results.push([b - a, c - b, d - c, d - a].map(|v| v.as_secs_f64() * 1000.));
            }
        }
        assert_eq!(
            wal_start,
            fs::metadata(&wal).unwrap().len(),
            "no idle writes"
        );
        println!(
            "release events={n}, warm 10 x fixed time, quota+1 local device, no network/CLI/IPC, WAL byte delta={}",
            fs::metadata(&wal).unwrap().len() as i64 - wal_start as i64
        );
        summarize(&results);
        results.clear();
        let mut file = fs::File::create(root.join("sessions/live.jsonl")).unwrap();
        for i in 0..10 {
            writeln!(
                file,
                "{}",
                serde_json::json!({
                    "timestamp":format!("2024-01-01T11:59:{i:02}Z"), "type":"event_msg",
                    "payload":{"type":"token_count","info":{"last_token_usage":{
                        "input_tokens":100+i, "cached_input_tokens":20, "output_tokens":10
                    }}}
                })
            )
            .unwrap();
            let a = Instant::now();
            let snapshot = svc
                .refresh(RefreshReason::SessionsChanged, NOW, |v| {
                    black_box(v);
                })
                .unwrap();
            let b = Instant::now();
            let data = svc.local_usage(NOW).unwrap();
            let c = Instant::now();
            let view = remote.presentation(&data);
            let d = Instant::now();
            assert_eq!(data.events.len(), n + i + 1);
            assert_eq!(
                snapshot.today.displayed_tokens,
                view.snapshot.today.displayed_tokens
            );
            results.push([b - a, c - b, d - c, d - a].map(|v| v.as_secs_f64() * 1000.));
        }
        println!("release events={n}, 10 x append 1 record, same local pipeline");
        summarize(&results);
    }
}

fn summarize(results: &[[f64; 4]]) {
    for (j, label) in ["refresh", "local_usage", "presentation", "total"]
        .iter()
        .enumerate()
    {
        let mut series: Vec<_> = results.iter().map(|v| v[j]).collect();
        series.sort_by(f64::total_cmp);
        println!(
            "{} milliseconds min {:.2} median {:.2} max {:.2}",
            label,
            series[0],
            (series[4] + series[5]) / 2.,
            series[9]
        );
    }
}
