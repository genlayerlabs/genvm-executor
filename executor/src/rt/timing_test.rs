use super::*;

fn spin(d: Duration) {
    let start = Instant::now();
    while start.elapsed() < d {
        std::hint::black_box(0);
    }
}

#[tokio::test]
async fn measure_splits_busy_and_wait() {
    let metrics = Metrics::default();
    measure(&metrics, "k", async {
        spin(Duration::from_millis(30));
        tokio::time::sleep(Duration::from_millis(30)).await;
    })
    .await;

    let map = metrics.vms.0.lock().unwrap();
    let k = &map["k"];
    assert_eq!(k.count, 1);
    assert!(k.cpu >= 20_000, "cpu {}", k.cpu);
    assert!(k.busy >= 30_000, "busy {}", k.busy);
    assert!(k.wait >= 25_000, "wait {}", k.wait);
    assert_eq!(k.wall, k.busy + k.wait);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_polls_count_as_parallel() {
    let metrics = std::sync::Arc::new(Metrics::default());
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let tasks = (0..2).map(|_| {
        let metrics = metrics.clone();
        let barrier = barrier.clone();
        tokio::spawn(async move {
            measure(&metrics, "k", async {
                barrier.wait();
                spin(Duration::from_millis(30));
            })
            .await;
        })
    });
    for t in tasks.collect::<Vec<_>>() {
        t.await.unwrap();
    }

    let parallel = serde_json::to_value(&metrics.concurrency).unwrap();
    assert_eq!(parallel["max_parallel"], 2);
    assert!(parallel["busy_parallel"].as_u64().unwrap() >= 20_000);
}

#[test]
fn process_snapshot_reports_rss() {
    let p = Process::snapshot();
    assert!(p.max_rss > 0);
    #[cfg(target_os = "linux")]
    assert!(p.virtual_peak.unwrap() >= p.max_rss);
}
