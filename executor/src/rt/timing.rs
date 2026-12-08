use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use genvm_common::stats::metric;

fn thread_cpu_time() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out pointer and the clock id is a constant
    let ret = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    if ret != 0 {
        return Duration::ZERO;
    }
    Duration::new(
        u64::try_from(ts.tv_sec).unwrap_or(0),
        u32::try_from(ts.tv_nsec).unwrap_or(0),
    )
}

/// Totals of all finished VMs of one kind. A VM's own work, wasm and host
/// functions alike, runs inside polls of its task; sub-VMs run in tasks of
/// their own. A VM dropped before finishing counts only in [`Concurrency`]
#[derive(Debug, Default, serde::Serialize)]
pub struct VmTimes {
    pub count: u64,
    /// Thread CPU time spent inside polls
    pub cpu: u64,
    /// Wall time spent inside polls, including blocking host I/O
    pub busy: u64,
    /// Wall time between the first poll and completion
    pub wall: u64,
    /// `wall - busy`: awaiting modules, sub-VMs, wasm compilation or the nondet queue
    pub wait: u64,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Vms(Mutex<BTreeMap<String, VmTimes>>);

impl Vms {
    fn record(&self, kind: &str, cpu: Duration, busy: Duration, wall: Duration) {
        let as_us = |d: Duration| u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(kind.to_owned()).or_default();
        let (wall, busy) = (as_us(wall), as_us(busy));
        entry.count = entry.count.saturating_add(1);
        entry.cpu = entry.cpu.saturating_add(as_us(cpu));
        entry.busy = entry.busy.saturating_add(busy);
        entry.wall = entry.wall.saturating_add(wall);
        entry.wait = entry.wait.saturating_add(wall.saturating_sub(busy));
    }
}

#[derive(Debug)]
struct ConcurrencyState {
    active: u64,
    since: Instant,
}

/// How long VM tasks were being polled at the same time
#[derive(Debug, serde::Serialize)]
pub struct Concurrency {
    #[serde(skip)]
    state: Mutex<ConcurrencyState>,
    /// Wall time with at least 1 VM inside a poll
    pub busy_any: metric::Time,
    /// Wall time with at least 2 VMs inside a poll
    pub busy_parallel: metric::Time,
    pub max_parallel: AtomicU64,
}

impl Default for Concurrency {
    fn default() -> Self {
        Self {
            state: Mutex::new(ConcurrencyState {
                active: 0,
                since: Instant::now(),
            }),
            busy_any: metric::Time::new(),
            busy_parallel: metric::Time::new(),
            max_parallel: AtomicU64::new(0),
        }
    }
}

impl Concurrency {
    fn change(&self, entering: bool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(state.since);
        if state.active >= 1 {
            self.busy_any.add(elapsed);
        }
        if state.active >= 2 {
            self.busy_parallel.add(elapsed);
        }
        state.since = now;
        if entering {
            state.active += 1;
            self.max_parallel.fetch_max(state.active, Ordering::Relaxed);
        } else {
            state.active -= 1;
        }
    }
}

struct PollGuard<'a>(&'a Concurrency);

impl<'a> PollGuard<'a> {
    fn new(concurrency: &'a Concurrency) -> Self {
        concurrency.change(true);
        Self(concurrency)
    }
}

impl Drop for PollGuard<'_> {
    fn drop(&mut self) {
        self.0.change(false);
    }
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Metrics {
    pub vms: Vms,
    pub concurrency: Concurrency,
}

/// Charges the polls of `fut` to `kind` in `metrics`. `fut` must not poll other
/// VMs inline, or their work is charged to it too
pub async fn measure<F: Future>(metrics: &Metrics, kind: &str, fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let mut cpu = Duration::ZERO;
    let mut busy = Duration::ZERO;
    let mut started = None;

    std::future::poll_fn(|cx| {
        let wall_start = Instant::now();
        let started = *started.get_or_insert(wall_start);
        let cpu_start = thread_cpu_time();

        let res = {
            let _guard = PollGuard::new(&metrics.concurrency);
            fut.as_mut().poll(cx)
        };

        cpu += thread_cpu_time().saturating_sub(cpu_start);
        let now = Instant::now();
        busy += now.saturating_duration_since(wall_start);

        if res.is_ready() {
            metrics
                .vms
                .record(kind, cpu, busy, now.saturating_duration_since(started));
        }
        res
    })
    .await
}

/// Whole-process counters, read once at report time
#[derive(Debug, serde::Serialize)]
pub struct Process {
    pub user_cpu: u64,
    pub system_cpu: u64,
    /// Peak resident set size, bytes
    pub max_rss: u64,
    /// Peak virtual size, bytes: every mapping, wasm memory reservations
    /// included. Absent where `/proc` is not available
    pub virtual_peak: Option<u64>,
}

impl Process {
    pub fn snapshot() -> Self {
        // SAFETY: an all-zero `rusage` is valid, `getrusage` only writes into it
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `usage` is a valid out pointer
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
            // SAFETY: as above
            usage = unsafe { std::mem::zeroed() };
        }
        let as_us = |tv: libc::timeval| {
            u64::try_from(tv.tv_sec)
                .unwrap_or(0)
                .saturating_mul(1_000_000)
                .saturating_add(u64::try_from(tv.tv_usec).unwrap_or(0))
        };
        let max_rss = u64::try_from(usage.ru_maxrss).unwrap_or(0);
        // Linux reports KiB, macOS bytes
        let max_rss = if cfg!(target_os = "macos") {
            max_rss
        } else {
            max_rss.saturating_mul(1024)
        };
        Self {
            user_cpu: as_us(usage.ru_utime),
            system_cpu: as_us(usage.ru_stime),
            max_rss,
            virtual_peak: virtual_peak(),
        }
    }
}

fn virtual_peak() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmPeak:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(kib.saturating_mul(1024))
}

#[cfg(test)]
#[path = "timing_test.rs"]
mod tests;
