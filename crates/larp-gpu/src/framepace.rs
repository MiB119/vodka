//! The frame pacer, off by default (`frame_pacing`: settings.ini and F10's Frame pacing row;
//! `LARP_FRAME_PACING`): where the title cannot keep its own frame interval, its frames are held to one even
//! interval that the scene does keep.
//!
//! What was measured (a scene of 9,500 draws, the title asking 16.7 ms and a frame taking about 31): with
//! the title's own frame wait (`crate::frame::wait`, the blocking wait for the flip event its submit thread
//! makes before each present) held to 33.3 ms, the times between presents are even to under a millisecond;
//! left alone they swing between 14 and 52 ms. The title's frame is a chain of threads (update, render,
//! submit) and the slow link is not the submit thread: held to 33.3 ms it comes to the wait 16 ms after the
//! frame before went and sleeps the other 17. That sleep is the chain's slack: the threads before the submit
//! thread get a frame ahead and their uneven times no longer reach the present. Held to less than the chain
//! can keep (29 to 31 ms there) the slack is gone, the submit thread comes to the wait 25 ms after the frame
//! before on average but anywhere between 8 and 45, and a quarter of the frames are late.
//!
//! So the submit thread's own time is not the interval the chain can keep, and neither is how long a frame is
//! held: held with slack, a frame comes after the same short time whether the interval is a little or far
//! over what the chain keeps (a session's lines: frames that came after 6 ms and were held 24 more, none
//! late, at 30 ms; a tenth of them late at 26). What does tell:
//! - the times between presents while nothing is held: what the chain does unpaced, on average;
//! - frames that come late while they are held: the chain is short of the interval, or it was a hitch;
//! - frames that come clearly after their usual time ([`usual_time`], [`after_usual`]): the chain had none
//!   ready when the submit thread asked, and the frame came as it was made. A chain far from its interval has
//!   one such frame in twelve or fewer, one near it a fifth to a half (walks through a town, held about 4 %
//!   over what it kept unheld: 20 to 50 in 100, 1 to 2 in 100 late). Several in a row: the times between their
//!   comings are the times the chain makes a frame in ([`chain_keeps`]), late or not yet;
//! - the usual time itself: the submit thread has less to do in a lighter scene.
//!
//! The pacer:
//! - Not holding (the start, a menu, a loading screen, any scene the title's own interval paces): the frames
//!   go as with the pacer off. When the median time between them is clearly over the title's interval, the
//!   title's wait is not pacing them: hold, at the mean time and a spread over it ([`engage`]).
//! - Holding: a frame goes one interval after the last one went, or at once when it comes later than that,
//!   and the next interval counts from then: no credit ([`due`]).
//!   Up: three late frames in twenty, by the margin, or to what the chain keeps where half of them are late
//!   ([`rise`]); six frames in a row after their usual time that the chain made clearly slower than the
//!   interval, toward what it made them in, three hundredths at most. One or two late frames, or a hitch, change
//!   nothing, and a lone frame later than the rest by far ([`SPIKE_MILLI`]) is not counted late at all.
//!   Down, with every frame while no more than two of the last twenty were late ([`fall`]), by how many of
//!   the last 24 came after their usual time: two or fewer, a hundredth (45 ms to 25 in two seconds of frames;
//!   less for a second or more after a rise, longer each time the chain fell behind about where it last did);
//!   five or fewer, an eighth of that; more, a little; the last two quicker the longer no frame was late
//!   ([`even_quickened`]). More late frames stop it. A usual time a quarter shorter than at the last rise is
//!   another scene, and the fast fall is free again at once.
//! - Frames that come to the wait in under half their usual time (a menu or the map over the world): let go
//!   at once ([`let_go`]), and measured again unheld.
//!
//! How near to what the chain keeps: the nearer, the higher the frame rate and the more frames late, and no rule
//! is free of that (simulated, one fixed interval does no better in a steady scene). These put up with about one
//! frame in ten late. Measured in the title, the view swept about quickly, some twenty turns of 16 s of each:
//! - unheld: 29.9 ms a frame, the times between presents changing by 26.1 ms from one to the next (95th
//!   percentile);
//! - held by stricter rules (two late frames in ten raised the interval, and it fell only with none late): 4.7 %
//!   more time a frame, changing by 4.0 ms;
//! - held by these: 1.8 % more, changing by 6.1 ms, 10.6 frames in 100 late.
//!
//! What this takes for granted: a chain with slack has its frames ready, so they come at their usual time, and
//! one near its interval shows it in frames that come after it before it shows it in late ones; frames that
//! come after their usual time come as the chain makes them; a scene's frames come late now and then at any
//! interval (a session: 2 in 100 at 37 ms and more, where the scene kept 27), so late frames are answered by a
//! small step and a steady way back down, not by an interval no frame is late at; and where nothing tells (a
//! held chain with slack looks the same at any interval), the interval goes down, not stays.
//!
//! [`arrived`] is asked by `crate::frame::wait` how long to hold the frame, and [`released`] is told when it
//! went. What it costs: each held frame waits before its present (the slack above), and frames come late by a
//! few milliseconds now and then where the interval is near what the scene keeps.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What a text of the row or of `LARP_FRAME_PACING` asks for (any case): `on` (also `1`, `true`, `yes`) or
/// `off` (also `0`, `false`, `no`); `None` for any other.
pub fn parse(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(false),
        "1" | "on" | "true" | "yes" => Some(true),
        _ => None,
    }
}

/// What [`ask`] was last given: 0 nothing (the variable is read), 1 off, 2 on.
static ASKED: AtomicU8 = AtomicU8::new(0);

/// The settings' `frame_pacing` (the file's row, the menu's change while the title runs, or the variable's
/// value where one is set). Takes effect at the title's next frame: a frame held at that moment goes at its
/// time (one interval at most, 50 ms), none after it is held, and what the pacer had learnt is dropped, so
/// that turned on again it starts unheld and measures.
pub fn ask(on: bool) {
    let now = 1 + u8::from(on);
    let was = ASKED.swap(now, Relaxed);
    if was == now {
        return;
    }
    *PACER.lock().unwrap_or_else(|p| p.into_inner()) = Pacer::NEW;
    HOLDING_US.store(0, Relaxed);
    if on {
        tracing::info!("frame pacer: on, the title's frame wait is held to an interval the scene keeps");
    } else if was != 0 {
        tracing::info!("frame pacer: off");
    }
}

/// Whether the pacer is on now: what [`ask`] was last given, else (no settings: a test, a tool) the
/// variable's, read once. Asked at every blocking frame wait, so a change of the row takes effect at the
/// next one.
pub fn asked() -> bool {
    match ASKED.load(Relaxed) {
        0 => {
            static ENV: OnceLock<bool> = OnceLock::new();
            *ENV.get_or_init(|| {
                let on = std::env::var("LARP_FRAME_PACING").ok().and_then(|v| parse(&v)).unwrap_or(false);
                if on {
                    tracing::info!("frame pacer: on (LARP_FRAME_PACING), the title's frame wait is held to an interval the scene keeps");
                }
                on
            })
        }
        n => n == 2,
    }
}

/// The interval the frames are held to now, microseconds (0: not holding), for [`status`].
static HOLDING_US: AtomicU32 = AtomicU32::new(0);

/// For the settings menu: how the pacer stands now, empty with nothing to say.
pub fn status() -> String {
    match (asked(), HOLDING_US.load(Relaxed)) {
        (false, _) => String::new(),
        (true, 0) => "Idle: the game is keeping a steady rate on its own.".to_owned(),
        (true, us) => format!("Active: frames evenly spaced at {:.1} ms ({:.1} a second).", f64::from(us) / 1000.0, 1_000_000.0 / f64::from(us)),
    }
}

/// How far over the unpaced frames' mean time the interval starts, in percent: the slack the title's threads
/// are first given. The interval then falls to what they need.
const SPREAD_PERCENT: u32 = 3;
/// How far the interval steps up when frames come late, in tenths of a percent: about what it stays
/// over the shortest interval the scene keeps.
const MARGIN_MILLI: u32 = 20;
/// The frames a quick release looks at.
const QUICK_FRAMES: usize = 12;

/// The frame times kept (from a frame let go to the next one's coming to the wait), the times between
/// frames let go that holding starts from, the last frames whose lateness raises the interval, and the
/// frames between looks at starting to hold.
const NATURAL: usize = 90;
const GAPS: usize = 30;
const RECENT: usize = 20;
const LOOK: u32 = 15;
/// Late frames among the last [`RECENT`] that raise the interval: fewer are hitches, or the price of the
/// frame rate.
const LATES: usize = 3;
/// Late frames among the last [`RECENT`] with which the interval still falls.
const FALL_LATES: usize = 2;
/// Late frames among the last [`RECENT`] that say the chain does not keep the interval at all.
const STARVED: usize = 10;
/// The last frames whose times between them say what such a chain does keep.
const STARVED_GAPS: usize = 10;
/// How far over what a starved chain keeps the interval is put, in thousandths.
const OVER_MILLI: u32 = 10;
/// A frame late by more than this share of the interval, in thousandths, is a spike: one with none in this many
/// frames before it is not counted late, and neither raises the interval nor holds up its fall. More of them are
/// the scene's.
const SPIKE_MILLI: u32 = 500;
const SPIKE_APART: u32 = 45;
/// The last frame times [`usual_time`] looks at, and which of them in order is the usual time's (the 6th
/// shortest of 24).
const WINDOW: usize = 24;
const USUAL: usize = 5;
/// Frames of the window after their usual time with which the interval still falls fast (a twelfth of them:
/// a chain far from its interval has that many, a session's lines say, and one near it a fifth to a half),
/// and with which it falls at the middle rate.
const FAR: usize = 2;
const NEAR: usize = 5;
/// What the interval falls by at a frame with no more than [`FALL_LATES`] of the last ones late, in
/// millionths: fast (45 ms to 25 in 59 frames), less fast where the chain fell behind lately (in 147 frames), at
/// the middle rate, and slowly (against the margin that late frames cost).
const FAST: u32 = 10_000;
const FAR_PARTS: u32 = 4_000;
const NEAR_PARTS: u32 = 1_200;
const SLOW: u32 = 500;
/// The middle and the slow rate grow by themselves once more every so many frames since a late one, up to
/// [`FAR_PARTS`]: the longer none is late, the further off the scene's least interval may be.
const QUICKEN: u32 = 15;
/// How far over the interval the chain is found to make its frames in ([`chain_keeps`]) for the interval to go
/// there, in thousandths, with none of the last frames late and with one: under that the frames' swing is as
/// likely, and late frames tell. (At a hundredth and at 4 hundredths, three rises in four in two walks through
/// a town were of this kind, with 1 frame in 100 and 1.6 late: they kept the interval longer than late frames
/// asked for.)
const BEHIND_MILLI: u32 = 150;
const BEHIND_LATE_MILLI: u32 = 100;
/// The most the interval rises at once from the times frames were made in, in thousandths.
const BEHIND_MOST_MILLI: u32 = 30;
/// Frames after a rise before the interval falls fast again: doubled, up to the most, each time the chain
/// falls behind about where it last did (or from under it: a fast fall goes some way under).
const REST: u32 = 45;
const REST_MOST: u32 = 90;
/// The usual time this far under what it was when the interval last rose (in thousandths): another scene.
/// (At a tenth, a walk through a town with the view turning, the usual time between 15 and 20 ms, had the fast
/// fall freed every few seconds and 4 frames in 100 late for 2.)
const LIGHTER_MILLI: u32 = 250;
/// The time a much quicker scene is told by ([`let_go`]): of the frames before, the one after the shortest
/// of this many. (Not their lower quartile: near what the chain keeps, few frames are ready for the submit
/// thread, and the others' times are the chain's. A scene getting lighter was then taken for a menu.)
const READY_IN: usize = 10;
/// Frames in a row after their usual time whose times of coming say what the chain keeps ([`chain_keeps`]).
/// (The first ones of such a run are the slow frames that started it: from three of them a chain whose frames
/// swing by a fifth was taken to keep a tenth more than it does.)
const RUN: u32 = 6;
/// Rises closer than this many frames are one rise's (the chain filling its slack again).
const BURST: u32 = 45;
/// Never slower than 20 frames a second.
const MOST_US: u32 = 50_000;
/// A time over this is a load or a hitch, not the scene's.
const HITCH_US: u64 = 250_000;
/// A frame this much past its time is late.
const LATE_US: u64 = 1_000;

/// The interval to start holding at, from the times `gaps` between the unheld frames (microseconds, any
/// order) and the title's own interval: none while the median is within 6 % of the title's (its own wait
/// paces the frames: a menu at 60, a cutscene at 30, a loading screen's quick frames among slow ones), else
/// the mean and the spread over it. The mean, as an unpaced chain's times swing about what it keeps; no more
/// than a fifth over the median, so that a few slow frames among quick ones hold little.
fn engage(gaps: &[u32], title_us: u32) -> Option<u32> {
    if gaps.is_empty() {
        return None;
    }
    let mut sorted = gaps.to_vec();
    sorted.sort_unstable();
    let median = f64::from(sorted[sorted.len() / 2]);
    if median <= f64::from(title_us) * 1.06 {
        return None;
    }
    let mean = sorted.iter().map(|&us| f64::from(us)).sum::<f64>() / sorted.len() as f64;
    Some(((mean.min(median * 1.2) * (1.0 + f64::from(SPREAD_PERCENT) / 100.0)) as u32).min(MOST_US))
}

/// The interval after frames came late at `now`: the margin over it, and where half of the last frames were
/// late (the chain cannot keep the interval at all: `starved` is a time between them, what it does keep, and
/// no hitch's) no less than a little over that.
fn rise(now: u32, starved: Option<u32>) -> u32 {
    let stepped = f64::from(now) * (1.0 + f64::from(MARGIN_MILLI) / 1000.0);
    let kept = starved.map_or(0.0, |us| f64::from(us) * (1.0 + f64::from(OVER_MILLI) / 1000.0));
    (stepped.max(kept) as u32).min(MOST_US)
}

/// What the chain keeps, from the times between the comings to the wait of the last frames `came`, each of
/// which came after its usual time, as did the one before them: the chain had none ready, so each came as it
/// was made, and their median (no hitch's, nor two hitches') is the time the chain makes a frame in. None
/// from none.
fn chain_keeps(came: &[u32]) -> Option<u32> {
    let mut sorted = came.to_vec();
    sorted.sort_unstable();
    sorted.get(sorted.len().checked_sub(1)? / 2).copied()
}

/// The interval lowered from `now` by `parts` in a million, at a frame that was not late.
fn fall(now: u32, parts: u32) -> u32 {
    (f64::from(now) * (1.0 - f64::from(parts) / 1e6)) as u32
}

/// The rate of a fall, `parts` in a million, after `quiet` frames with none late ([`QUICKEN`]).
fn even_quickened(parts: u32, quiet: u32) -> u32 {
    parts.saturating_mul(1 + quiet / QUICKEN).min(FAR_PARTS)
}

/// The usual time of the last [`WINDOW`] frame times `natural` (oldest first; none while there are
/// fewer): their 6th shortest, the submit thread's own work on a frame that was ready for it. A chain with
/// slack has its frames ready, and they come at the usual time whatever the interval; one near what it keeps
/// has not, now and then, and the frame comes when it is made.
fn usual_time(natural: &[u32]) -> Option<u32> {
    let mut sorted = natural.get(natural.len().checked_sub(WINDOW)?..)?.to_vec();
    sorted.sort_unstable();
    Some(sorted[USUAL])
}

/// The usual time to tell frames by, from the one so far `was` (0: none) and the last frames' `usual`: down
/// to theirs at once, up to it three parts in a thousand a frame. A chain held at just what it keeps has its
/// frames ready late for seconds on end, all about as late, and the last frames' usual time is then theirs.
fn usual_next(was: u32, usual: u32) -> u32 {
    if was == 0 { usual } else { usual.min(was + (was * 3 / 1000).max(1)) }
}

/// Of the last [`WINDOW`] frame times `natural` (oldest first): how many came clearly after the usual
/// time `usual`, and whether the last one did. Clearly after is a quarter over it, 3 ms at least.
fn after_usual(natural: &[u32], usual: u32) -> (usize, bool) {
    let after = usual + (usual / 4).max(3_000);
    let window = &natural[natural.len().saturating_sub(WINDOW)..];
    (window.iter().filter(|&&us| us > after).count(), window.last().is_some_and(|&us| us > after))
}

/// Whether held frames are let go at once: the last [`QUICK_FRAMES`] of the frame times `natural` (oldest
/// first) each took under half the usual time of those before them (their lower tenth: the frames the
/// chain had ready; ones it had not come later, and the chain's catching up after them is no lighter scene).
/// Held frames' own times do not otherwise say what the scene keeps, but frames that light are another
/// scene's (a menu or the map over the world).
fn let_go(natural: &[u32]) -> bool {
    if natural.len() < QUICK_FRAMES * 3 {
        return false;
    }
    let (before, last) = natural.split_at(natural.len() - QUICK_FRAMES);
    let mut sorted = before.to_vec();
    sorted.sort_unstable();
    let slowest = last.iter().copied().max().unwrap_or(0);
    f64::from(slowest) < f64::from(sorted[sorted.len() / READY_IN]) * 0.5
}

/// Whether the interval `interval_us` holds frames while the title's own is `title_us`: only when it is
/// clearly the longer. Where the title's own wait binds, that wait alone paces the frames, as with the pacer off.
fn holds(interval_us: u32, title_us: u32) -> bool {
    f64::from(interval_us) > f64::from(title_us) * 1.02
}

/// A frame comes to the wait `since_us` after the last one was let go, with the interval `interval_us`: how
/// long it is held, and how late it is (one of the two is 0). No credit: a late frame is not held, and the
/// next one's time counts from when the late one goes.
fn due(since_us: u64, interval_us: u32) -> (u64, u64) {
    let interval = u64::from(interval_us);
    (interval.saturating_sub(since_us), since_us.saturating_sub(interval))
}

/// What the log's line says of the frames since the last one.
struct Stats {
    frames: u32,
    held: u32,
    held_us: u64,
    held_most_us: u64,
    late: u32,
    late_most_us: u64,
    natural: Vec<u32>,
    /// Frames that came clearly after their usual time ([`usual_time`]).
    after: u32,
    /// Times the interval rose (and how many of them before frames were late: from the times they were made in),
    /// frames it fell at fast and slowly, times holding started and let go.
    rose: u32,
    rose_made: u32,
    fell_fast: u32,
    fell: u32,
    started: u32,
    let_go: u32,
    /// The shortest and longest interval held to (0: none).
    least_us: u32,
    most_us: u32,
}

impl Stats {
    const NEW: Stats = Stats {
        frames: 0,
        held: 0,
        held_us: 0,
        held_most_us: 0,
        late: 0,
        late_most_us: 0,
        natural: Vec::new(),
        after: 0,
        rose: 0,
        rose_made: 0,
        fell_fast: 0,
        fell: 0,
        started: 0,
        let_go: 0,
        least_us: 0,
        most_us: 0,
    };
}

struct Pacer {
    /// The interval now, microseconds (0: not holding).
    interval_us: u32,
    /// When the last frame was let go: its time on the schedule when it was held, else when it went.
    anchor: Option<Instant>,
    /// The time the frame now held is to go at.
    target: Option<Instant>,
    /// When the last frame really went, and the last times between such, microseconds.
    went: Option<Instant>,
    gaps: VecDeque<u32>,
    /// The last frame times, microseconds from a frame let go to the next one's coming to the wait.
    natural: VecDeque<u32>,
    /// When the last frame came to the wait, and the last times between such, microseconds.
    came: Option<Instant>,
    between: VecDeque<u32>,
    /// Frames in a row that came after their usual time, now.
    run: u32,
    /// Whether each of the last held frames was late.
    recent: VecDeque<bool>,
    /// Frames since holding was last looked at starting (not holding).
    since_look: u32,
    /// Late frames since the interval last rose (or since none of the last frames was late), and frames since it rose.
    lates: u32,
    since_rise: u32,
    /// Frames since the last one that counted as late, and since the last spike.
    quiet: u32,
    since_spike: u32,
    /// The scene's least interval as far as is known, a margin under where the interval last rose to (0: not
    /// known), and the frames after a rise before the interval falls fast again.
    known_us: u32,
    /// The usual time frames are told by ([`usual_next`]; 0: too few frames), and what it was when the
    /// interval last rose.
    usual_us: u32,
    edge_usual_us: u32,
    wait: u32,
    stats: Stats,
    logged: Option<Instant>,
}

impl Pacer {
    const NEW: Pacer = Pacer {
        interval_us: 0,
        anchor: None,
        target: None,
        went: None,
        gaps: VecDeque::new(),
        natural: VecDeque::new(),
        came: None,
        between: VecDeque::new(),
        run: 0,
        recent: VecDeque::new(),
        since_look: 0,
        lates: 0,
        since_rise: u32::MAX,
        quiet: 0,
        since_spike: u32::MAX,
        known_us: 0,
        usual_us: 0,
        edge_usual_us: 0,
        wait: REST,
        stats: Stats::NEW,
        logged: None,
    };

    /// Holding stops: the frames are measured again unheld.
    fn stop(&mut self) {
        self.interval_us = 0;
        self.gaps.clear();
        self.recent.clear();
        self.run = 0;
        self.since_look = 0;
    }

    /// Not holding, a frame came: holding starts when the frames between looks ask for it.
    fn unheld(&mut self, title_us: u32) {
        self.since_look += 1;
        if self.since_look < LOOK || self.gaps.len() < GAPS {
            return;
        }
        self.since_look = 0;
        if let Some(interval) = engage(self.gaps.make_contiguous(), title_us)
            && holds(interval, title_us)
        {
            self.interval_us = interval;
            // The unheld frames' times are those of a chain with nothing ready: not what held ones are told by.
            self.natural.clear();
            self.recent.clear();
            self.lates = 0;
            self.quiet = 0;
            self.since_rise = u32::MAX;
            self.known_us = 0;
            self.usual_us = 0;
            self.edge_usual_us = 0;
            self.wait = REST;
            self.stats.started += 1;
            tracing::debug!(interval_us = interval, "frame pacer: the title's frames are held");
        }
    }

    /// Holding, a frame came, `late_us` after its time (0: before it): the interval follows. False when holding
    /// stopped.
    fn held(&mut self, late_us: u64, title_us: u32) -> bool {
        if let_go(self.natural.make_contiguous()) {
            let keep = self.natural.len() - QUICK_FRAMES;
            self.natural.drain(..keep);
            self.stats.let_go += 1;
            tracing::debug!(was_us = self.interval_us, "frame pacer: the frames are much quicker, let go at once");
            self.stop();
            return false;
        }
        self.since_spike = self.since_spike.saturating_add(1);
        let spike = late_us * 1_000 > u64::from(self.interval_us) * u64::from(SPIKE_MILLI);
        let alone = spike && self.since_spike > SPIKE_APART;
        if spike {
            self.since_spike = 0;
        }
        let late = late_us > LATE_US && !alone;
        self.quiet = if late { 0 } else { self.quiet.saturating_add(1) };
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(late);
        self.since_rise = self.since_rise.saturating_add(1);
        let lates = self.recent.iter().filter(|&&l| l).count();
        let natural = self.natural.make_contiguous();
        let usual = usual_time(natural).map(|usual| usual_next(self.usual_us, usual));
        self.usual_us = usual.unwrap_or(0);
        // (Too few frames to tell by: none is at its usual time, and none after it.)
        let (afters, after) = usual.map_or((0, false), |usual| after_usual(natural, usual));
        self.stats.after += u32::from(after);
        self.run = if after { self.run + 1 } else { 0 };
        // Frames in a row with none ready for the submit thread: they come as the chain makes them, and where
        // that is slower than the interval the chain is falling behind it, late frames or none yet. The interval
        // goes to what the chain keeps and the margin, at once.
        // (The first of the run came after a frame that was ready: its time is not the chain's.)
        let keeps = (self.run >= RUN && self.between.len() == RUN as usize).then(|| chain_keeps(&self.between.make_contiguous()[1..])).flatten();
        let behind = if lates > 0 { BEHIND_LATE_MILLI } else { BEHIND_MILLI };
        if let Some(keeps) = keeps.filter(|&us| f64::from(us) > f64::from(self.interval_us) * (1.0 + f64::from(behind) / 1000.0)) {
            // (No more than three hundredths at once: the frames that start such a run are slow ones, and a chain whose
            // frames swing by a fifth was taken to keep a sixth more than it does. One that does keep more has
            // its frames late next, and that is answered in full.)
            let most = (f64::from(self.interval_us) * (1.0 + f64::from(BEHIND_MOST_MILLI) / 1000.0)) as u32;
            self.rose(rise(keeps, None).min(most));
            self.stats.rose_made += 1;
            return true;
        }
        if late {
            self.lates += 1;
            // Three since the interval last rose, all among the last twenty, are the scene; fewer are put up with.
            if lates < LATES || self.lates < LATES as u32 {
                return true;
            }
            // Half of the last frames late: the chain does not keep the interval at all, and the time between the
            // frames is what it does keep (the late ones went as they came): the 4th shortest of ten, as hitches
            // and the slow frames that made the others late are among them.
            let starved = (lates >= STARVED && self.gaps.len() >= STARVED_GAPS).then(|| {
                let mut last: Vec<u32> = self.gaps.iter().rev().take(STARVED_GAPS).copied().collect();
                last.sort_unstable();
                last[3]
            });
            self.rose(rise(self.interval_us, starved));
            return true;
        }
        if lates > FALL_LATES {
            return true;
        }
        if lates == 0 {
            self.lates = 0;
        }
        let Some(usual) = usual else { return true };
        if f64::from(usual) < f64::from(self.edge_usual_us) * (1.0 - f64::from(LIGHTER_MILLI) / 1000.0) {
            // The submit thread has clearly less to do for a frame than when the interval rose: another scene,
            // and nothing is known of its least interval.
            self.known_us = 0;
            self.edge_usual_us = 0;
            self.wait = REST;
            self.since_rise = u32::MAX;
        }
        // Few frames after their usual time: the chain has slack, the fewer the more. Fast only where the chain
        // did not fall behind lately (a chain that shows nothing until it does is not run into again and again).
        let parts = if afters <= FAR && self.since_rise >= self.wait {
            self.stats.fell_fast += 1;
            FAST
        } else if afters <= FAR {
            self.stats.fell += 1;
            FAR_PARTS
        } else if afters <= NEAR {
            self.stats.fell += 1;
            even_quickened(NEAR_PARTS, self.quiet)
        } else {
            self.stats.fell += 1;
            even_quickened(SLOW, self.quiet)
        };
        self.interval_us = fall(self.interval_us, parts);
        if !holds(self.interval_us, title_us) {
            // Down to the title's own interval: its own wait paces the frames again.
            self.stop();
            return false;
        }
        true
    }

    /// The interval rises to `to`: a margin under that is the scene's least, as far as is known now.
    fn rose(&mut self, to: u32) {
        let to = to.max(self.interval_us);
        let least = (f64::from(to) / (1.0 + f64::from(MARGIN_MILLI) / 1000.0)) as u32;
        // Risen to about where it last rose to, or from under it (a fast fall goes some way under the least before
        // frames show it): the scene's least interval is still there, and the next fast fall waits longer.
        // From elsewhere: another scene. Rises in a row are one (the chain's slack is gone and frames come late
        // until it is filled again), and the last of them has the least.
        if self.since_rise > BURST {
            let near = self.known_us != 0 && (0.8..1.05).contains(&(f64::from(least) / f64::from(self.known_us)));
            self.wait = if near { (self.wait * 2).min(REST_MOST) } else { REST };
        }
        tracing::debug!(interval_us = to, was_us = self.interval_us, least_us = least, "frame pacer: the chain fell behind, the interval rose");
        self.interval_us = to;
        self.edge_usual_us = self.usual_us;
        self.known_us = least;
        self.lates = 0;
        self.run = 0;
        self.since_rise = 0;
        self.stats.rose += 1;
    }

    /// The log's line, every five seconds.
    fn line(&mut self, now: Instant, title_us: u32) {
        let Some(logged) = self.logged else {
            self.logged = Some(now);
            return;
        };
        if now.saturating_duration_since(logged) < Duration::from_secs(5) {
            return;
        }
        self.logged = Some(now);
        let mut s = std::mem::replace(&mut self.stats, Stats::NEW);
        if s.frames == 0 {
            return;
        }
        s.natural.sort_unstable();
        let at = |share: f64| s.natural.get(((s.natural.len().max(1) - 1) as f64 * share).round() as usize).map_or(0.0, |&us| f64::from(us) / 1e3);
        tracing::info!(
            "frame pacer: interval {:.2} ms ({}; held to between {:.2} and {:.2} ms; the title's own {:.2} ms) \
             over {} frames: {} held, {:.2} ms on average, the longest {:.2} ms; {} late, the latest by {:.2} ms; the \
             frames' own time median {:.2} ms, 90th percentile {:.2}, longest {:.2}, {} after the usual; the interval \
             rose {} times ({} of them ahead of late frames), fell fast at {} frames and less at {}, holding started {} times and let go {}; the \
             scene's least known {:.2} ms, the usual time {:.2} ms",
            f64::from(self.interval_us) / 1e3,
            if holds(self.interval_us, title_us) { "holding" } else { "not holding" },
            f64::from(s.least_us) / 1e3,
            f64::from(s.most_us) / 1e3,
            f64::from(title_us) / 1e3,
            s.frames,
            s.held,
            s.held_us as f64 / 1e3 / f64::from(s.held.max(1)),
            s.held_most_us as f64 / 1e3,
            s.late,
            s.late_most_us as f64 / 1e3,
            at(0.5),
            at(0.9),
            at(1.0),
            s.after,
            s.rose,
            s.rose_made,
            s.fell_fast,
            s.fell,
            s.started,
            s.let_go,
            f64::from(self.known_us) / 1e3,
            f64::from(self.usual_us) / 1e3,
        );
    }
}

static PACER: Mutex<Pacer> = Mutex::new(Pacer::NEW);

/// A frame of the title's comes to its blocking wait for the flip event before its present, at `now`, with
/// the title's own interval `title`: how long the pacer holds it, or `None` where it does not hold (the
/// title's own wait then paces the frame as with the pacer off). [`released`] is to be told when the
/// frame went.
pub(crate) fn arrived(now: Instant, title: Duration) -> Option<Duration> {
    let title_us = title.as_micros().min(u128::from(u32::MAX)) as u32;
    let mut e = PACER.lock().unwrap_or_else(|p| p.into_inner());
    let held = e.arrived(now, title_us);
    HOLDING_US.store(if held.is_some() { e.interval_us } else { 0 }, Relaxed);
    held
}

impl Pacer {
    /// [`arrived`], of this state.
    fn arrived(&mut self, now: Instant, title_us: u32) -> Option<Duration> {
        let e = self;
        e.stats.frames += 1;
        e.line(now, title_us);
        e.target = None;
        let anchor = e.anchor?;
        let since = now.saturating_duration_since(anchor).as_micros() as u64;
        // A load or a hitch is no frame time and no late frame: it goes at once, and the schedule starts again.
        let hitch = since > HITCH_US;
        let between = e.came.replace(now).map(|came| now.saturating_duration_since(came).as_micros() as u64);
        if !hitch {
            if e.natural.len() == NATURAL {
                e.natural.pop_front();
            }
            e.natural.push_back(since as u32);
            e.stats.natural.push(since as u32);
            if e.between.len() == RUN as usize {
                e.between.pop_front();
            }
            e.between.push_back(between.unwrap_or(since).min(HITCH_US) as u32);
        }
        if !holds(e.interval_us, title_us) {
            e.unheld(title_us);
            // Holding starts with the next frame: this one was not measured against the interval.
            return None;
        } else if !hitch {
            if !e.held(due(since, e.interval_us).1, title_us) {
                return None;
            }
        }
        let interval = e.interval_us;
        if !holds(interval, title_us) {
            return None;
        }
        e.stats.least_us = if e.stats.least_us == 0 { interval } else { e.stats.least_us.min(interval) };
        e.stats.most_us = e.stats.most_us.max(interval);
        let (hold, late) = due(since, interval);
        if hold > 0 {
            e.stats.held += 1;
            e.stats.held_us += hold;
            e.stats.held_most_us = e.stats.held_most_us.max(hold);
            e.target = Some(anchor + Duration::from_micros(u64::from(interval)));
        } else if late > LATE_US && !hitch {
            e.stats.late += 1;
            e.stats.late_most_us = e.stats.late_most_us.max(late);
        }
        Some(Duration::from_micros(hold))
    }

    /// [`released`], of this state.
    fn released(&mut self, now: Instant) {
        let e = self;
        if let Some(went) = e.went.replace(now) {
            let gap = now.saturating_duration_since(went).as_micros() as u64;
            if gap <= HITCH_US {
                if e.gaps.len() == GAPS {
                    e.gaps.pop_front();
                }
                e.gaps.push_back(gap as u32);
            }
        }
        e.anchor = Some(match e.target.take() {
            Some(target) if now >= target && now - target < Duration::from_millis(2) => target,
            _ => now,
        });
    }
}

/// The frame [`arrived`] was asked about went at `now`: the next one's time counts from here. A held
/// frame counts as gone at its time on the schedule (the wait's few microseconds over do not add up); one
/// that was not held, or whose wait ended early or long after, at `now`.
pub(crate) fn released(now: Instant) {
    PACER.lock().unwrap_or_else(|p| p.into_inner()).released(now);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        for text in ["on", " ON ", "1", "true", "yes"] {
            assert_eq!(parse(text), Some(true), "{text}");
        }
        for text in ["off", "Off", "0", "false", "no"] {
            assert_eq!(parse(text), Some(false), "{text}");
        }
        for text in ["", "smooth", "even", "2", "60"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn holding_starts_only_where_the_titles_own_wait_does_not_pace() {
        // An unpaced chain at the title's 16.7 ms: late frames and the queued ones behind them, mean 31 ms.
        // Held at the mean and 3 %, not at the 45 ms of its slow end.
        let swing: Vec<u32> = (0..30).map(|i| [45_000, 17_000, 31_000][i % 3]).collect();
        assert_eq!(engage(&swing, 16_667), Some(31_930));
        // A menu at 60 and a cutscene at 30: the title's own wait paces them.
        assert_eq!(engage(&[16_700; 30], 16_667), None);
        assert_eq!(engage(&[33_400; 30], 33_333), None);
        // A loading screen: frames on the title's interval and a few slow ones.
        let mut load = vec![16_700; 24];
        load.extend([200_000; 6]);
        assert_eq!(engage(&load, 16_667), None);
        // Mostly slow frames with a few very slow ones: no more than a fifth over the median.
        let mut uneven = vec![30_000; 24];
        uneven.extend([200_000; 6]);
        assert_eq!(engage(&uneven, 16_667), Some(37_080));
        // Never slower than 20 frames a second; nothing from no frames.
        assert_eq!(engage(&[90_000; 30], 16_667), Some(50_000));
        assert_eq!(engage(&[], 16_667), None);
    }

    #[test]
    fn the_interval_rises_a_step_or_to_what_the_chain_keeps_and_falls_every_frame() {
        // Late frames: the margin over the interval.
        assert_eq!(rise(32_000, None), 32_640);
        // Half the frames late (the scene got heavier): a little over what the chain keeps, if that is more.
        assert_eq!(rise(32_000, Some(40_000)), 40_400);
        assert_eq!(rise(32_000, Some(29_000)), 32_640);
        assert_eq!(rise(49_500, Some(60_000)), 50_000);
        // A frame on time: down a hundredth where the scene is far lighter, less where it is not.
        assert_eq!(fall(32_000, FAST), 31_680);
        assert_eq!(fall(32_000, NEAR_PARTS), 31_961);
        assert_eq!(fall(32_000, SLOW), 31_984);
        // The lesser rates grow while no frame is late, up to the one after a rise.
        assert_eq!([0, 14, 15, 45].map(|quiet| even_quickened(SLOW, quiet)), [500, 500, 1_000, 2_000]);
        assert_eq!([0, 15, 1_000].map(|quiet| even_quickened(NEAR_PARTS, quiet)), [1_200, 2_400, 4_000]);
        // 45 ms to 25 in two seconds of frames.
        assert!((0..59).fold(45_000, |us, _| fall(us, FAST)) < 25_000);
    }

    #[test]
    fn frames_after_their_usual_time_are_told_from_the_rest() {
        // Too few frames to tell.
        assert_eq!(usual_time(&[16_000; 23]), None);
        // A chain with slack: the submit thread's own time, a little uneven.
        let mut natural: Vec<u32> = (0..24).map(|i| 16_000 + [0, 900, 0, 1_800][i % 4]).collect();
        assert_eq!(usual_time(&natural), Some(16_000));
        assert_eq!(after_usual(&natural, 16_000), (0, false));
        // One frame the chain had not ready (it came when it was made), then two more: a quarter over the usual.
        natural.push(27_000);
        assert_eq!(after_usual(&natural, 16_000), (1, true));
        natural.extend([20_100, 16_500]);
        assert_eq!((usual_time(&natural), after_usual(&natural, 16_000)), (Some(16_000), (2, false)));
        // Short own times: 3 ms over at least.
        assert_eq!(after_usual(&[6_000, 8_900], 6_000), (0, false));
        assert_eq!(after_usual(&[6_000, 9_100], 6_000), (1, true));
        // A chain held at just what it keeps: every frame ready late, all about as late. Their usual time is
        // theirs; the one they are told by comes down to a window's at once and goes up to it slowly.
        assert_eq!(usual_time(&[26_000; 24]), Some(26_000));
        assert_eq!(usual_next(0, 26_000), 26_000);
        assert_eq!(usual_next(16_000, 26_000), 16_048);
        assert_eq!(usual_next(16_000, 12_000), 12_000);
        assert_eq!(after_usual(&[26_000; 24], 16_048), (24, true));
        // 100 frames of it (three seconds): a third up. A scene with more for the submit thread to do is known
        // for one in that time.
        assert!((21_400..21_700).contains(&(0..100).fold(16_000, |us, _| usual_next(us, 26_000))));
    }

    #[test]
    fn no_credit_is_given_and_the_titles_own_wait_is_left_alone() {
        // On time: held for the rest of the interval. Late: not held, and late by the rest.
        assert_eq!(due(30_000, 33_000), (3_000, 0));
        assert_eq!(due(33_000, 33_000), (0, 0));
        assert_eq!(due(45_000, 33_000), (0, 12_000));
        // The frame after a late one counts from when the late one went: one that comes 21 ms later is held 12
        // ms, where a schedule with credit let it go at once.
        assert_eq!(due(21_000, 33_000).0, 12_000);
        // The title's own interval binds (a menu at 60, a cutscene at 30): nothing held.
        assert!(!holds(0, 16_667));
        assert!(!holds(16_900, 16_667));
        assert!(!holds(31_000, 33_333));
        assert!(holds(33_800, 16_667));
    }

    #[test]
    fn held_frames_are_let_go_when_they_come_much_quicker() {
        // The world's frames come to the wait after 16 ms; a menu's after 2.
        let mut natural = vec![16_000; 60];
        assert!(!let_go(&natural));
        natural.extend([2_000; 11]);
        assert!(!let_go(&natural));
        natural.push(2_500);
        assert!(let_go(&natural));
        // One of the world's among them, or too few frames to tell: held.
        natural.push(15_000);
        assert!(!let_go(&natural));
        assert!(!let_go(&[2_000; 20]));
        // The world's own swing (13 to 45 ms about a median of 25) is not that.
        let swing: Vec<u32> = (0..90).map(|i| [25_000, 13_000, 45_000, 26_000, 24_000][i % 5]).collect();
        assert!(!let_go(&swing));
        // Near what the chain keeps most frames come as it makes them, and a lighter scene's as the submit thread
        // works: no menu. A menu's after that are.
        let mut near = vec![36_000; 66];
        near.extend([16_000; 12]);
        near.extend([13_000; 12]);
        assert!(!let_go(&near));
        near.extend([2_500; 12]);
        assert!(let_go(&near[12..]));
    }

    /// The one test that turns the pacer on: the others work on states of their own.
    #[test]
    fn the_row_turns_the_pacer_on_and_off_at_once_and_it_starts_again_unheld() {
        let title = Duration::from_micros(16_667);
        // Frames that come 31 ms after the one before went, each let go when its hold is over; the last hold.
        let frames = |from: &mut Instant, n: usize| {
            let mut last = None;
            for _ in 0..n {
                *from += Duration::from_millis(31);
                last = arrived(*from, title);
                *from += last.unwrap_or_default();
                released(*from);
            }
            last
        };
        let unheld = |p: &Pacer| p.interval_us == 0 && p.anchor.is_none() && p.target.is_none() && p.went.is_none() && p.gaps.is_empty() && p.natural.is_empty() && p.stats.frames == 0 && p.logged.is_none();
        let state = || PACER.lock().unwrap_or_else(|p| p.into_inner());

        ask(true);
        assert!(asked());
        assert_eq!(status(), "Idle: the game is keeping a steady rate on its own.");
        let mut now = Instant::now();
        // Measured unheld first, then held: 3 % over the 31 ms the frames take.
        assert_eq!(frames(&mut now, 20), None);
        assert_eq!(frames(&mut now, 20), Some(Duration::from_micros(930)));
        assert_eq!(state().interval_us, 31_930);
        assert!(status().starts_with("Active: frames evenly spaced at 31.9 ms ("), "{}", status());
        // Asked for again: nothing learnt is dropped.
        ask(true);
        assert_eq!(state().interval_us, 31_930);

        // Off, with a frame held at that moment: no frame after it is asked about, and nothing is left.
        now += Duration::from_millis(31);
        assert!(arrived(now, title).is_some());
        ask(false);
        assert!(!asked());
        assert!(unheld(&state()));
        assert_eq!(status(), "");
        // The held frame goes (`crate::frame::wait` tells of it as it was asked about it).
        released(now + Duration::from_millis(2));

        // On again: what that frame left is dropped too; unheld, and measured from nothing.
        ask(true);
        assert!(unheld(&state()));
        assert_eq!(frames(&mut now, 20), None);
        assert_eq!(state().interval_us, 0);
        assert!(frames(&mut now, 40).is_some());
        ask(false);
        assert!(!asked() && unheld(&state()));
    }

    /// The title's chain of threads, as the pacer's module text has it and as far as its lines tell: the threads
    /// before the submit thread start on a frame when the submit thread takes the one before, make it in `make`
    /// and hand it on; the submit thread takes a frame when the last one went, or when it is handed on if that
    /// is later (the frame comes after its usual time then), works `own` on it and comes to the wait. So a
    /// frame made in more than the interval comes after its usual time and the next starts that much behind;
    /// one made in less wins it back; a frame is late when the chain is behind by the whole of the submit
    /// thread's slack. Times in microseconds from `start`.
    struct Chain {
        start: Instant,
        /// The frames go as without the pacing.
        unheld: bool,
        /// When the frame now made was handed on, when the submit thread took the last one, when that went.
        handed: f64,
        took: f64,
        went: f64,
        seed: u64,
        /// The times between the frames let go, the interval at each, and whether each was late.
        gaps: Vec<f64>,
        intervals: Vec<u32>,
        lates: Vec<bool>,
    }

    impl Chain {
        fn new() -> Chain {
            Chain { start: Instant::now(), unheld: false, handed: 0.0, took: 0.0, went: 0.0, seed: 0x2545_F491_4F6C_DD1D, gaps: Vec::new(), intervals: Vec::new(), lates: Vec::new() }
        }

        /// A number from -1 to 1, the same ones every run.
        fn noise(&mut self) -> f64 {
            self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.seed >> 33) as f64 / (1u64 << 31) as f64) * 2.0 - 1.0
        }

        /// One frame through `e`: made in `make`, the submit thread's own work `own`, the title's interval 16.67 ms.
        fn frame(&mut self, e: &mut Pacer, make: f64, own: f64) {
            let at = |us: f64| self.start + Duration::from_micros(us.round() as u64);
            self.handed = self.took + make;
            self.took = self.went.max(self.handed);
            let came = self.took + own;
            let held = if self.unheld { None } else { e.arrived(at(came), 16_667) };
            let interval = if held.is_some() { e.interval_us } else { 0 };
            let goes = match held {
                Some(held) => came + held.as_micros() as f64,
                // Not held: the title's own wait.
                None => came.max(self.went + 16_667.0),
            };
            e.released(at(goes));
            self.lates.push(interval != 0 && came > self.went + f64::from(interval) + LATE_US as f64);
            self.gaps.push(goes - self.went);
            self.intervals.push(interval);
            self.went = goes;
        }

        /// `frames` frames of a scene whose chain keeps `keeps` (each frame's making within `swing` of it, as a
        /// share), the submit thread's own work `own`, and every `hitch_every`th frame (0: none) `hitch` longer.
        fn scene(&mut self, e: &mut Pacer, frames: usize, keeps: f64, swing: f64, own: f64, hitch_every: usize, hitch: f64) {
            for i in 0..frames {
                let make = keeps * (1.0 + swing * self.noise()) + if hitch_every != 0 && i % hitch_every == hitch_every - 1 { hitch } else { 0.0 };
                let own = own * (1.0 + 0.1 * self.noise());
                self.frame(e, make, own);
            }
        }

        /// The mean time between the last `frames` frames let go, and the 95th percentile of its change from one
        /// frame to the next.
        fn last(&self, frames: usize) -> (f64, f64) {
            let gaps = &self.gaps[self.gaps.len() - frames..];
            let mut steps: Vec<f64> = gaps.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
            steps.sort_by(f64::total_cmp);
            (gaps.iter().sum::<f64>() / frames as f64, steps[steps.len() * 95 / 100])
        }
    }

    /// The scenes of the tests below: what the chain keeps, how far a frame's making swings about it, and the
    /// submit thread's own work on a frame.
    const SCENES: [(f64, f64, f64); 4] = [(31_000.0, 0.05, 16_800.0), (31_000.0, 0.2, 16_800.0), (22_000.0, 0.1, 16_000.0), (27_000.0, 0.15, 6_000.0)];

    #[test]
    fn the_pacer_finds_the_interval_a_scene_keeps_and_follows_it() {
        let mut c = Chain::new();
        let mut e = Pacer::NEW;
        // Holding starts within 45 frames, at 3 % over the mean.
        c.scene(&mut e, 45, 31_000.0, 0.05, 16_800.0, 0, 0.0);
        assert_eq!(c.intervals[28], 0);
        assert!((31_000..=33_000).contains(&e.interval_us), "{}", e.interval_us);
        // It comes to what the scene keeps and stays about it: the frames go at the chain's own rate.
        c.scene(&mut e, 1_500, 31_000.0, 0.05, 16_800.0, 0, 0.0);
        assert!(c.intervals[600..].iter().all(|&us| (26_000..=31_000 * 110 / 100).contains(&us)), "{:?}", c.intervals[600..].iter().max());
        assert!((30_500.0..31_000.0 * 1.03).contains(&c.last(900).0), "{}", c.last(900).0);
        // The scene gets heavier (40 ms): up within a second of frames, and no further than a tenth over it.
        c.scene(&mut e, 30, 40_000.0, 0.05, 18_000.0, 0, 0.0);
        assert!((39_000..=44_000).contains(&e.interval_us), "{}", e.interval_us);
        // Lighter again (25 ms, and less for the submit thread to do): down within three seconds of frames, held
        // all the way.
        c.scene(&mut e, 100, 25_000.0, 0.05, 13_000.0, 0, 0.0);
        assert!(e.interval_us < 27_000, "{}", e.interval_us);
        assert!(c.intervals[1_575..].iter().all(|&us| us != 0));
        let world = c.intervals.len();
        // A menu over the world (2 ms frames, the title's own interval binds): let go at once, and not held again.
        c.scene(&mut e, 120, 2_000.0, 0.0, 2_000.0, 0, 0.0);
        let menu = &c.intervals[world..];
        assert!(menu[QUICK_FRAMES + 1..].iter().all(|&us| us == 0), "{:?}", &menu[..20]);
    }

    /// The session that showed the fault: a scene that gets heavier, with hitches, then much lighter. The
    /// pacer before this one (two late frames in ten raised the interval 3 % or to 8 % over the mean of the
    /// last times, hitches among them; it fell 0.5 to 1.5 % every 15 frames, after 150 to 600 frames without)
    /// held this chain's heavier scene to 42.2 ms a frame where it keeps 39.6, and its lighter scene to 42.9 ms
    /// over its frames 60 to 120, 40.2 over 120 to 240 and 33.6 over 240 to 480, where the chain keeps 22; in
    /// the session itself late frames kept it there for minutes.
    #[test]
    fn a_scene_that_gets_lighter_is_followed_within_seconds() {
        for (own, by) in [(11_500.0, 90), (16_000.0, 240)] {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 300, 24_000.0, 0.15, 14_000.0, 0, 0.0);
            // Heavier, and a hitch of 70 ms every 45 frames: the frames go at the chain's rate (the hitches are
            // 1.6 ms of every frame's 39.6), not at one the hitches left behind.
            c.scene(&mut e, 900, 38_000.0, 0.15, 16_000.0, 45, 70_000.0);
            assert!(c.last(450).0 < 39_556.0 * 1.04, "{}", c.last(450).0);
            // Much lighter. With less for the submit thread to do as well (fewer draws), the interval is down
            // within 90 frames; with the same (the fast fall waits out the last rise), within 240.
            c.scene(&mut e, by + 240, 22_000.0, 0.15, own, 0, 0.0);
            let after = c.last(240).0;
            assert!(after < 22_000.0 * 1.05, "own {own}: {after}");
            assert!(*c.intervals[c.intervals.len() - 240..].iter().max().unwrap() < 26_000, "own {own}");
        }
    }

    #[test]
    fn a_steady_scene_is_held_evenly_at_the_rate_it_keeps() {
        // Unheld, this chain's frames are 10 ms apart from one time between them to the next (95th percentile);
        // held, under 3 ms where the chain's frames swing little and under 4 where more, at no more than 5 %
        // under the rate the chain keeps, with one late frame in six at most.
        for (keeps, swing, own) in SCENES {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 2_400, keeps, swing, own, 0, 0.0);
            let (mean, step) = c.last(1_200);
            let lates = c.lates[1_200..].iter().filter(|&&late| late).count();
            assert!(mean < keeps * 1.05, "{keeps} {swing} {own}: mean {mean}");
            // (Late frames are the price of the rate the chain keeps: they are late by little.)
            let (even, few) = if swing <= 0.05 { (3_000.0, 17) } else { (4_000.0, 15) };
            assert!(step < even, "{keeps} {swing} {own}: step {step}");
            assert!(lates <= 1_200 * few / 100, "{keeps} {swing} {own}: {lates} late");
        }
        let mut c = Chain::new();
        for _ in 0..600 {
            let (make, own) = (31_000.0 * (1.0 + 0.2 * c.noise()), 16_800.0 * (1.0 + 0.1 * c.noise()));
            c.handed = c.took + make;
            c.took = c.went.max(c.handed);
            let goes = (c.took + own).max(c.went + 16_667.0);
            c.gaps.push(goes - c.went);
            c.went = goes;
        }
        assert!(c.last(500).1 > 8_000.0, "{}", c.last(500).1);
    }

    #[test]
    fn one_hitch_does_not_raise_the_interval_for_long() {
        for (keeps, swing, own) in SCENES {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 2_400, keeps, swing, own, 0, 0.0);
            // A frame 90 ms longer in the making, and three frames 30 ms longer each: the frames go at the rate
            // they did within 150 frames.
            for hitch in [[90_000.0, 0.0, 0.0], [30_000.0; 3]] {
                let before = c.intervals[c.intervals.len() - 300..].iter().sum::<u32>() / 300;
                let rate = c.last(300).0;
                let from = c.intervals.len();
                for hitch in hitch {
                    c.frame(&mut e, keeps + hitch, own);
                }
                c.scene(&mut e, 450, keeps, swing, own, 0, 0.0);
                let most = *c.intervals[from..from + 300].iter().max().unwrap();
                let after = c.last(300).0;
                // (A fifth: what a chain whose frames swing by a fifth is taken to keep, from two of them.)
                assert!(f64::from(most) < f64::from(before) * 1.2, "{keeps} {swing} {own}: {before} to {most}");
                assert!(after < rate * 1.03, "{keeps} {swing} {own}: {rate}, {after} after");
            }
        }
    }

    /// A busy scene shaped by a session's lines (the frames' own time median 19 ms and 90th percentile 29): the
    /// chain makes a frame in 27 ms, give or take up to a third, drifting by some hundredths over seconds, one in
    /// twelve up to 26 ms longer. With `level`, the scene is another every 200 frames, up to that share lighter
    /// or heavier, and has a hitch of 120 ms every 500. Returns the mean time a frame was made in.
    fn busy(c: &mut Chain, e: &mut Pacer, frames: usize, level: f64) -> f64 {
        let (mut drift, mut now, mut made) = (0.0, 0.0, 0.0);
        for i in 0..frames {
            drift = drift * 0.995 + 0.012 * c.noise();
            if i % 200 == 0 {
                now = level * c.noise();
            }
            let slow = if c.noise() > 1.0 - 2.0 / 12.0 { 13_000.0 * (1.0 + c.noise()) } else { 0.0 };
            let hitch = if level != 0.0 && i % 500 == 499 { 120_000.0 } else { 0.0 };
            let make = 27_000.0 * (1.0 + now) * (1.0 + drift + 0.18 * (c.noise() + c.noise())) + slow + hitch;
            let own = 17_000.0 * (1.0 + 0.15 * c.noise()) * (1.0 + now);
            made += make;
            c.frame(e, make, own);
        }
        made / frames as f64
    }

    /// Steady: 28.6 ms a frame unheld, changing by 18.8 ms (95th percentile); held 29.8, 8.9, 12 frames in 100
    /// late. Changing: 28.7 and 19.7; held 30.1, 9.5 and 13. (The stricter rules the module's text tells of held
    /// the two at 30.9 and 5.2, and 31.3 and 6.0, with 6 and 7 in 100 late.)
    #[test]
    fn a_busy_scene_is_held_near_the_rate_it_keeps_and_far_more_evenly() {
        for level in [0.0, 0.2] {
            let [unheld, held] = [true, false].map(|unheld| {
                let mut c = Chain { unheld, ..Chain::new() };
                let mut e = Pacer::NEW;
                let keeps = busy(&mut c, &mut e, 24_000, level);
                let (mean, step) = c.last(23_000);
                let lates = c.lates[1_000..].iter().filter(|&&late| late).count() as f64 / 230.0;
                // How far the interval wanders within 150 frames (about 5 seconds), on average.
                let wander = c.intervals[1_000..].chunks(150).map(|w| f64::from(w.iter().max().unwrap() - w.iter().min().unwrap())).sum::<f64>() / 154.0;
                println!("level {level}, unheld {unheld}: made in {keeps:.0}, a frame {mean:.0}, step p95 {step:.0}, {lates:.1} % late, wander {wander:.0}");
                (mean, step, lates, wander)
            });
            assert!(held.0 < unheld.0 * 1.06, "{} of {}", held.0, unheld.0);
            assert!(held.1 < unheld.1 * 0.55, "{} of {}", held.1, unheld.1);
            assert!(held.2 < 14.0, "{}", held.2);
            // The interval does not go up and down by itself: a tenth where the scene is steady.
            assert!(held.3 < if level == 0.0 { 3_500.0 } else { 5_500.0 }, "{}", held.3);
        }
    }

    #[test]
    fn the_interval_comes_down_within_seconds_of_a_heavy_scene() {
        for (to, own) in [(22_000.0, 11_500.0), (22_000.0, 16_000.0), (25_000.0, 14_000.0)] {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 900, 38_000.0, 0.2, 17_000.0, 0, 0.0);
            c.scene(&mut e, 600, to, 0.2, own, 0, 0.0);
            let down = c.intervals[900..].iter().position(|&us| f64::from(us) < to * 1.08).unwrap();
            assert!(down < 75, "{to} {own}: {down}");
            // It stays there, held all the way.
            assert!(c.last(300).0 < to * 1.08, "{to} {own}: {}", c.last(300).0);
            assert!(c.intervals[900..].iter().all(|&us| us != 0), "{to} {own}");
        }
    }

    #[test]
    fn one_spike_does_not_hold_the_interval_up() {
        // The spike alone: no late frame is counted, and the interval does not rise.
        let mut e = Pacer { interval_us: 24_000, since_spike: 200, natural: vec![13_000; 60].into(), ..Pacer::NEW };
        assert!(e.held(139_000, 16_667));
        assert!(e.interval_us < 24_000 && e.quiet == 1 && e.recent.iter().all(|&late| !late));
        // Another soon after it is the scene's.
        assert!(e.held(40_000, 16_667));
        assert_eq!((e.quiet, e.recent.iter().filter(|&&late| late).count()), (0, 1));
        // In a scene, 163 ms and two slow frames after it, thirty times: two seconds after it the interval is where
        // it was.
        let mut c = Chain::new();
        let mut e = Pacer::NEW;
        c.scene(&mut e, 900, 24_000.0, 0.2, 13_000.0, 0, 0.0);
        let (mut before, mut after) = (0.0, 0.0);
        let mean = |us: &[u32]| us.iter().map(|&us| f64::from(us)).sum::<f64>() / us.len() as f64;
        for _ in 0..30 {
            before += mean(&c.intervals[c.intervals.len() - 40..]);
            for make in [163_000.0, 34_000.0, 34_000.0] {
                c.frame(&mut e, make, 13_000.0);
            }
            c.scene(&mut e, 80, 24_000.0, 0.2, 13_000.0, 0, 0.0);
            after += mean(&c.intervals[c.intervals.len() - 10..]);
            c.scene(&mut e, 200, 24_000.0, 0.2, 13_000.0, 0, 0.0);
        }
        assert!(after < before * 1.03, "{before} {after}");
    }
}
