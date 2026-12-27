use std::time::{Duration, Instant};

/// The footer samples CPU, RAM and the clock on this cadence instead of on
/// every frame. The UI asks for a repaint after the same interval so the clock
/// keeps ticking while repterm is idle.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// Linux exposes process CPU time in units of `USER_HZ`; this is the value used
/// by every mainstream Linux build. It is only a fallback when `sysconf` fails.
const DEFAULT_CLOCK_TICKS: f64 = 100.0;

#[derive(Default)]
pub struct SessionStats {
    last_sample: Option<Instant>,
    prev_cpu_ticks: Option<u64>,
    prev_cpu_at: Option<Instant>,
    pub cpu_percent: Option<f32>,
    pub ram_bytes: Option<u64>,
    pub clock: String,
}

impl SessionStats {
    pub fn new() -> Self {
        let mut stats = Self::default();
        stats.refresh(Instant::now());
        stats
    }

    /// Refreshes the sampled values when the interval elapsed. Returns whether
    /// a sample was taken so callers can decide when to repaint.
    pub fn refresh_if_due(&mut self) -> bool {
        let now = Instant::now();
        let due = self
            .last_sample
            .map(|last| now.duration_since(last) >= SAMPLE_INTERVAL)
            .unwrap_or(true);
        if due {
            self.refresh(now);
        }
        due
    }

    fn refresh(&mut self, now: Instant) {
        self.last_sample = Some(now);
        self.clock = clock_label();

        let cpu_ticks = process_cpu_ticks();
        if let (Some(previous_ticks), Some(previous_at), Some(current_ticks)) =
            (self.prev_cpu_ticks, self.prev_cpu_at, cpu_ticks)
        {
            let elapsed = now.duration_since(previous_at).as_secs_f64();
            if elapsed > 2.0 * SAMPLE_INTERVAL.as_secs_f64() {
                self.cpu_percent = None;
            } else if elapsed > 0.0 {
                let used = current_ticks.saturating_sub(previous_ticks) as f64;
                let percent = used / clock_ticks_per_second() / elapsed * 100.0;
                self.cpu_percent = Some(percent as f32);
            }
        }
        self.prev_cpu_ticks = cpu_ticks;
        self.prev_cpu_at = Some(now);

        self.ram_bytes = resident_bytes();
    }

    pub fn cpu_label(&self) -> String {
        cpu_label(self.cpu_percent)
    }

    pub fn ram_label(&self) -> String {
        ram_label(self.ram_bytes)
    }
}

fn cpu_label(percent: Option<f32>) -> String {
    match percent {
        Some(percent) => format!("CPU {percent:.0}%"),
        None => "CPU --".to_owned(),
    }
}

fn ram_label(bytes: Option<u64>) -> String {
    match bytes {
        Some(bytes) => format!("RAM {:.0} MB", bytes as f64 / (1024.0 * 1024.0)),
        None => "RAM --".to_owned(),
    }
}

fn clock_label() -> String {
    local_clock()
}

/// Local wall-clock time as `HH:MM:SS`, or `clock n/a` if `localtime_r` fails.
fn local_clock() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: `tm` points to valid writable memory and `seconds` outlives the
    // call. `localtime_r` only writes through the supplied pointer.
    let ok = unsafe { !libc::localtime_r(&seconds, tm.as_mut_ptr()).is_null() };
    if ok {
        // SAFETY: a non-null return means `localtime_r` initialized `tm`.
        let tm = unsafe { tm.assume_init() };
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    } else {
        "clock n/a".to_owned()
    }
}

fn clock_ticks_per_second() -> f64 {
    // SAFETY: `sysconf` has no preconditions and `_SC_CLK_TCK` is a constant.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 {
        ticks as f64
    } else {
        DEFAULT_CLOCK_TICKS
    }
}

fn process_cpu_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    parse_proc_stat(&stat)
}

fn parse_proc_stat(stat: &str) -> Option<u64> {
    // The executable name in field 2 may contain spaces and parentheses, so
    // split after the final ')' and index from field 3 (state).
    let fields = stat.rsplit_once(')')?.1.split_whitespace();
    let values: Vec<&str> = fields.collect();
    // utime is field 14, stime is field 15; after the command they are at
    // indexes 11 and 12.
    let utime = values.get(11)?.parse::<u64>().ok()?;
    let stime = values.get(12)?.parse::<u64>().ok()?;
    Some(utime + stime)
}

fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_vm_rss(&status)
}

fn parse_vm_rss(status: &str) -> Option<u64> {
    let line = status
        .lines()
        .find(|line| line.starts_with("VmRSS:"))?
        .strip_prefix("VmRSS:")?;
    let kib = line.split_whitespace().next()?.parse::<u64>().ok()?;
    Some(kib * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_cpu_sample_after_hidden_interval_is_discarded() {
        let mut stats = SessionStats {
            cpu_percent: Some(42.0),
            prev_cpu_ticks: Some(100),
            prev_cpu_at: Some(Instant::now() - 10 * SAMPLE_INTERVAL),
            ..SessionStats::default()
        };
        stats.refresh(Instant::now());
        assert_eq!(stats.cpu_percent, None);
    }

    #[test]
    fn cpu_label_shows_percent_or_pending_value() {
        let mut stats = SessionStats::default();
        assert_eq!(stats.cpu_label(), "CPU --");
        stats.cpu_percent = Some(12.6);
        assert_eq!(stats.cpu_label(), "CPU 13%");
        assert_eq!(cpu_label(Some(12.6)), "CPU 13%");
        assert_eq!(cpu_label(None), "CPU --");
    }

    #[test]
    fn ram_label_uses_megabytes_or_pending_value() {
        let mut stats = SessionStats::default();
        assert_eq!(stats.ram_label(), "RAM --");
        stats.ram_bytes = Some(64 * 1024 * 1024);
        assert_eq!(stats.ram_label(), "RAM 64 MB");
        assert_eq!(ram_label(Some(64 * 1024 * 1024)), "RAM 64 MB");
        assert_eq!(ram_label(None), "RAM --");
    }

    #[test]
    fn clock_label_is_not_empty() {
        assert!(!clock_label().is_empty());
    }

    #[test]
    fn parses_cpu_ticks_after_command_name_with_spaces() {
        let stat = "42 (rep term) S 0 0 0 0 0 0 0 0 0 0 120 30 0";
        assert_eq!(parse_proc_stat(stat), Some(150));
    }

    #[test]
    fn parses_resident_memory_from_status() {
        let status = "Name:\trepterm\nVmRSS:\t  2048 kB\n";
        assert_eq!(parse_vm_rss(status), Some(2 * 1024 * 1024));
        assert_eq!(parse_vm_rss("Name:\trepterm\n"), None);
    }
}
