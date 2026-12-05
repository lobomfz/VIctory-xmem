//! The benchmark run the menu starts: `run.sh` restarts the game with
//! `VICTORY_BENCH=rt` or `nort` over the user's settings, and the game
//! closes itself after `VICTORY_BENCH_MINUTES`. Here: what was asked, and
//! the frame rate figures.

/// Minutes at the start left out of the figures (loading and menus), in
/// runs of at least twice this.
pub const SKIPPED_SECONDS: f64 = 60.0;

/// Whether this process is a benchmark run.
pub fn running() -> bool {
    std::env::var("VICTORY_BENCH").is_ok_and(|v| v == "rt" || v == "nort")
}

/// How long the run lasts: `VICTORY_BENCH_MINUTES`, 5 without it.
pub fn minutes() -> u64 {
    std::env::var("VICTORY_BENCH_MINUTES")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|m| (1..=240).contains(m))
        .unwrap_or(5)
}

/// The seconds from the title's first look at the input in which a benchmark
/// run presses Enter, to get past the start screens. The taps also stop as
/// soon as real content renders (see `start_screen`), so the window can be
/// long: slow boots reach the start screen well past a minute.
const ENTER_SECONDS: std::ops::Range<f64> = 5.0..300.0;

/// The cumulative draw-call count the gpu side reports every presented frame.
static DRAWN_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Draw calls since the previous report.
static DRAWN_DELTA: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Called by the gpu side every presented frame with the cumulative count.
pub fn note_drawn_total(total: u64) {
    let last = DRAWN_TOTAL.swap(total, std::sync::atomic::Ordering::Relaxed);
    DRAWN_DELTA.store(
        total.saturating_sub(last).min(u32::MAX as u64) as u32,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Whether the title still shows its trivial start screen: that draws about
/// a dozen calls per frame, while menus and the world draw hundreds.
fn start_screen() -> bool {
    DRAWN_DELTA.load(std::sync::atomic::Ordering::Relaxed) < 100
}

/// Whether Enter is down at `seconds`: briefly, once a second.
fn enter_down(seconds: f64) -> bool {
    ENTER_SECONDS.contains(&seconds) && seconds.fract() < 0.15
}

static FIRST_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This is a first run that gets into the world by itself.
pub fn set_first_run() {
    FIRST_RUN.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a plain play run taps Enter too: VICTORY_AUTO_ENTER=1.
pub fn auto_enter() -> bool {
    std::env::var("VICTORY_AUTO_ENTER").is_ok_and(|v| v == "1")
}

/// Whether a benchmark, a first run, or VICTORY_AUTO_ENTER=1 holds Enter
/// down now: only while the title is still on its start screen.
pub fn presses_enter() -> bool {
    static SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    (running()
        || auto_enter()
        || FIRST_RUN.load(std::sync::atomic::Ordering::Relaxed))
        && start_screen()
        && enter_down(
            SINCE
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs_f64(),
        )
}

/// The times between presented frames, in seconds.
#[derive(Default)]
pub struct Recorder {
    frames: Vec<f64>,
}

#[derive(Debug, PartialEq)]
pub struct Summary {
    /// The seconds the figures cover, and the frames in them.
    pub seconds: f64,
    pub frames: usize,
    pub average: f64,
    /// The frame rate of the frame 99% are quicker than.
    pub low_1pct: f64,
    /// The slowest and quickest whole second.
    pub lowest: f64,
    pub highest: f64,
}

impl Recorder {
    pub fn add(&mut self, seconds: f64) {
        if seconds > 0.0 {
            self.frames.push(seconds);
        }
    }

    pub fn summary(&self) -> Option<Summary> {
        let total: f64 = self.frames.iter().sum();
        // (A 2 minute run's frames add up to just under 2 minutes: the last
        // one is not among them.)
        let skip = if total >= 2.0 * SKIPPED_SECONDS - 10.0 {
            SKIPPED_SECONDS
        } else {
            0.0
        };
        let mut at = 0.0;
        let first = self.frames.iter().position(|dt| {
            at += dt;
            at > skip
        })?;
        let frames = &self.frames[first..];
        let seconds: f64 = frames.iter().sum();
        let average = frames.len() as f64 / seconds;
        let mut sorted = frames.to_vec();
        sorted.sort_by(f64::total_cmp);
        let slow = sorted[((sorted.len() as f64 * 0.99) as usize).min(sorted.len() - 1)];
        let (mut lowest, mut highest) = (f64::INFINITY, 0.0f64);
        let (mut span, mut count) = (0.0, 0u32);
        for dt in frames {
            span += dt;
            count += 1;
            if span >= 1.0 {
                let fps = f64::from(count) / span;
                lowest = lowest.min(fps);
                highest = highest.max(fps);
                (span, count) = (0.0, 0);
            }
        }
        if highest == 0.0 {
            (lowest, highest) = (average, average);
        }
        Some(Summary {
            seconds,
            frames: frames.len(),
            average,
            low_1pct: 1.0 / slow,
            lowest,
            highest,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_minute_of_a_long_run_is_left_out() {
        let mut r = Recorder::default();
        (0..60).for_each(|_| r.add(1.0));
        (0..3000).for_each(|_| r.add(0.02));
        (0..300).for_each(|_| r.add(0.1));
        let s = r.summary().unwrap();
        assert_eq!(s.frames, 3300);
        assert!((s.average - 3300.0 / 90.0).abs() < 0.01);
        assert!((s.lowest - 10.0).abs() < 0.5 && (s.highest - 50.0).abs() < 0.5);
        assert!((s.low_1pct - 10.0).abs() < 0.01);
    }

    #[test]
    fn enter_is_tapped_once_a_second_until_the_window_closes() {
        assert!(!enter_down(1.05));
        assert!(enter_down(5.05) && !enter_down(5.5) && enter_down(65.05) && enter_down(299.05));
        assert!(!enter_down(300.05));
    }

    #[test]
    fn a_two_minute_run_leaves_the_first_minute_out_too() {
        let mut r = Recorder::default();
        (0..2399).for_each(|_| r.add(0.05));
        assert!(r.summary().unwrap().seconds < 60.0);
    }

    #[test]
    fn a_short_run_keeps_every_frame() {
        let mut r = Recorder::default();
        (0..100).for_each(|_| r.add(0.05));
        assert_eq!(r.summary().unwrap().frames, 100);
        assert_eq!(Recorder::default().summary(), None);
    }
}
