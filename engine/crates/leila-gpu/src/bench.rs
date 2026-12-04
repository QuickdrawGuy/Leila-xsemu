#![cfg_attr(not(windows), allow(dead_code))]

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const ROWS_QUEUED: usize = 1024;
pub(crate) const SLEEP: Duration = Duration::from_millis(50);
pub(crate) const FLUSH_EVERY: Duration = Duration::from_millis(250);
pub(crate) const PROCESS_EVERY: u64 = 16;
pub(crate) const SYSTEM_EVERY: u64 = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Fmt {
    Int,
    Us,
    Ns,
    Mb,
    F32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    G,
    D,
}

macro_rules! columns {
    ($($id:ident $name:literal $fmt:ident $kind:ident,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[allow(dead_code)]
        #[repr(usize)]
        pub(crate) enum C {
            $($id,)*
        }
        pub(crate) const COLUMNS: &[(&str, Fmt, Kind)] = &[$(($name, Fmt::$fmt, Kind::$kind),)*];
    };
}

columns! {
    Present "present" Int G,
    HostRow "host_row" Int G,
    PaceFrame "pace_frame" Int G,
    UnixUs "unix_us" Int G,
    ElapsedMs "elapsed_ms" Ns G,
    FrameMs "frame_ms" Ns G,
    PresentCallMs "present_call_ms" Us G,
    PresentStatus "present_status" Int G,
    RowsLost "rows_lost" Int D,
    TagPresent "tag_present" Int G,
    TagSeg "tag_seg" Int G,
    TagX "tag_x" F32 G,
    TagY "tag_y" F32 G,
    TagZ "tag_z" F32 G,
    TagHeading "tag_heading" F32 G,
    TagSpeed "tag_speed" F32 G,
    TagSpare "tag_spare" F32 G,
    TagSeq "tag_seq" Int G,
    TitlePresents "title_presents" Int D,
    TitleIntervalMs "title_interval_ms" Us D,
    TitleInPresentMs "title_in_present_ms" Us D,
    SubmitBeforePrepMs "submit_before_prep_ms" Us D,
    PrepMs "prep_ms" Us D,
    CopiesMs "copies_ms" Us D,
    CopiesMb "copies_mb" Mb D,
    TexRefreshMs "tex_refresh_ms" Us D,
    TexRefreshReadMb "tex_refresh_read_mb" Mb D,
    CopybackMs "copyback_ms" Us D,
    CopybackMb "copyback_mb" Mb D,
    WorkedMs "worked_ms" Us D,
    WaitedCardMs "waited_card_ms" Us D,
    CardIdleMs "card_idle_ms" Us D,
    CardIdleBehindMs "card_idle_behind_ms" Us D,
    CardIdleOpenMs "card_idle_open_ms" Us G,
    Settles "settles" Int D,
    SettleMs "settle_ms" Us D,
    CardListsMs "card_lists_ms" Us D,
    CardLists "card_lists" Int D,
    CardSyncMs "card_sync_ms" Us D,
    CardCheckMs "card_check_ms" Us D,
    CardReadUptoPresent "card_read_upto_present" Int G,
    Draws "draws" Int D,
    Dispatches "dispatches" Int D,
    Dropped "dropped" Int D,
    DropNotMade "drop_not_made" Int D,
    DropRefused "drop_refused" Int D,
    DropLeftOut "drop_left_out" Int D,
    DropBind "drop_bind" Int D,
    DropOther "drop_other" Int D,
    PipeQueued "pipe_queued" Int G,
    PipeMade "pipe_made" Int D,
    PipeMadeMs "pipe_made_ms" Us D,
    PipeLoaded "pipe_loaded" Int D,
    PipeLoadedMs "pipe_loaded_ms" Us D,
    PipeWaitMs "pipe_wait_ms" Us D,
    PipeWaitsWithoutPipeline "pipe_waits_without_pipeline" Int D,
    CompilePutOff "compile_put_off" Int D,
    ShaderMisses "shader_misses" Int D,
    ShaderHits "shader_hits" Int D,
    TexPassMs "tex_pass_ms" Us D,
    TexPasses "tex_passes" Int D,
    TexCensusPace "tex_census_pace" Int G,
    TexQueue "tex_queue" Int G,
    TexDue "tex_due" Int G,
    TexDueLayerLate "tex_due_layer_late" Int G,
    TexDueTitleLate "tex_due_title_late" Int G,
    TexHeldNow "tex_held_now" Int G,
    TexQueueTitleMem "tex_queue_title_mem" Int G,
    TexPartial "tex_partial" Int G,
    TexOldestDueFrames "tex_oldest_due_frames" Int G,
    TexUploaded "tex_uploaded" Int D,
    TexUploadedMb "tex_uploaded_mb" Mb D,
    TexServedFirstLook "tex_served_first_look" Int D,
    TexServedFirstLookDueFrames "tex_served_first_look_due_frames" Int D,
    TexServedAfterAbsent "tex_served_after_absent" Int D,
    TexServedAfterAbsentWriteFrames "tex_served_after_absent_write_frames" Int D,
    TexHeldRoom "tex_held_room" Int D,
    TexHeldRoomMb "tex_held_room_mb" Mb D,
    TexPassCut "tex_pass_cut" Int D,
    TexPassLeft "tex_pass_left" Int D,
    TexLetGo "tex_let_go" Int D,
    TexLetGoMb "tex_let_go_mb" Mb D,
    TexRemade "tex_remade" Int D,
    TexRemadeMb "tex_remade_mb" Mb D,
    TexMade "tex_made" Int D,
    TexStreamedOut "tex_streamed_out" Int D,
    LvlLeftEmpty "lvl_left_empty" Int D,
    LvlRequeued "lvl_requeued" Int D,
    VramUsedMb "vram_used_mb" Mb G,
    VramAgeMs "vram_age_ms" Int G,
    VramBudgetMb "vram_budget_mb" Mb G,
    SharedUsedMb "shared_used_mb" Mb G,
    SharedBudgetMb "shared_budget_mb" Mb G,
    TexLineMb "tex_line_mb" Mb G,
    TexWeighedMb "tex_weighed_mb" Mb G,
    Room "room" Int G,
    HostTexCopiesMb "host_tex_copies_mb" Mb G,
    TitleCopiesMb "title_copies_mb" Mb G,
    StagingMb "staging_mb" Mb G,
    ProcPrivateMb "proc_private_mb" Mb G,
    ProcWsMb "proc_ws_mb" Mb G,
    SysAvailPhysMb "sys_avail_phys_mb" Mb G,
    SysCommitLeftMb "sys_commit_left_mb" Mb G,
    SysCommitLimitMb "sys_commit_limit_mb" Mb G,
    HostPressured "host_pressured" Int G,
    UploadRefused "upload_refused" Int G,
    AllocFailed "alloc_failed" Int D,
    IdleLetGoRuns "idle_let_go_runs" Int D,
    IdleLetGoMs "idle_let_go_ms" Us D,
    EventsLost "events_lost" Int D,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const PHASE_TWO: [C; 11] = [
    C::DropNotMade,
    C::DropRefused,
    C::DropLeftOut,
    C::DropBind,
    C::DropOther,
    C::TexHeldRoom,
    C::TexHeldRoomMb,
    C::TexPassCut,
    C::TexPassLeft,
    C::AllocFailed,
    C::EventsLost,
];

const _: () = assert!(COLUMNS.len() <= 128);

pub(crate) fn header() -> String {
    COLUMNS.iter().map(|&(name, ..)| name).collect::<Vec<_>>().join(",")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Row {
    values: [u64; COLUMNS.len()],
    known: u128,
}

impl Row {
    pub(crate) const EMPTY: Row = Row { values: [0; COLUMNS.len()], known: 0 };

    pub(crate) fn set(&mut self, c: C, value: u64) {
        self.put_at(c as usize, value);
    }

    pub(crate) fn set_opt(&mut self, c: C, value: Option<u64>) {
        match value {
            Some(value) => self.set(c, value),
            None => self.clear_at(c as usize),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn get(&self, c: C) -> Option<u64> {
        self.get_at(c as usize)
    }

    fn get_at(&self, i: usize) -> Option<u64> {
        ((self.known >> i) & 1 != 0).then(|| self.values[i])
    }

    fn put_at(&mut self, i: usize, value: u64) {
        self.values[i] = value;
        self.known |= 1 << i;
    }

    fn clear_at(&mut self, i: usize) {
        self.values[i] = 0;
        self.known &= !(1 << i);
    }
}

pub(crate) fn deltas(cur: &mut Row, prev: &mut Row) {
    for (i, &(_, _, kind)) in COLUMNS.iter().enumerate() {
        if kind != Kind::D {
            continue;
        }
        let Some(now) = cur.get_at(i) else {
            continue;
        };
        match prev.get_at(i) {
            Some(before) => {
                let change = now.wrapping_sub(before) as i64;
                if change >= 0 {
                    prev.put_at(i, now);
                    cur.put_at(i, change as u64);
                } else {
                    cur.put_at(i, 0);
                }
            }
            None => {
                prev.put_at(i, now);
                cur.clear_at(i);
            }
        }
    }
}

pub(crate) fn format_row(row: &Row, out: &mut String) {
    use std::fmt::Write as _;
    for (i, &(_, fmt, _)) in COLUMNS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let Some(v) = row.get_at(i) else {
            continue;
        };
        let ms = |us: u64| (us / 1000, us % 1000);
        let _ = match fmt {
            Fmt::Int => write!(out, "{v}"),
            Fmt::Us => {
                let (whole, part) = ms(v);
                write!(out, "{whole}.{part:03}")
            }
            Fmt::Ns => {
                let (whole, part) = ms(v / 1000 + u64::from(v % 1000 >= 500));
                write!(out, "{whole}.{part:03}")
            }
            Fmt::Mb => {
                let tenths = v / 100_000 + u64::from(v % 100_000 >= 50_000);
                write!(out, "{}.{}", tenths / 10, tenths % 10)
            }
            Fmt::F32 => write!(out, "{}", f32::from_bits(v as u32)),
        };
    }
    out.push('\n');
}

#[derive(Default)]
struct Shared {
    lost: AtomicU64,
    asked: AtomicU64,
    done: AtomicU64,
    stop: AtomicBool,
    gone: AtomicBool,
}

pub(crate) struct Bench {
    epoch: Instant,
    epoch_unix_us: u64,
    rows: SyncSender<Row>,
    built: AtomicU64,
    shared: Arc<Shared>,
    writer: std::thread::Thread,
    joined: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Bench {
    pub(crate) fn start(path: &Path, now: Instant) -> io::Result<Bench> {
        let mut file = BufWriter::with_capacity(1 << 20, File::create_new(path)?);
        file.write_all(header().as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        let (rows, received) = std::sync::mpsc::sync_channel(ROWS_QUEUED);
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        let shown = path.display().to_string();
        let joined = std::thread::Builder::new()
            .name("leila-bench".into())
            .spawn(move || write_rows(received, file, &theirs, &shown))?;
        let epoch_unix_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_micros() as u64);
        Ok(Bench {
            epoch: now,
            epoch_unix_us,
            rows,
            built: AtomicU64::new(0),
            shared,
            writer: joined.thread().clone(),
            joined: Mutex::new(Some(joined)),
        })
    }

    pub(crate) fn micros(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.epoch).as_micros() as u64
    }

    pub(crate) fn unix_us(&self, at: Instant) -> u64 {
        self.epoch_unix_us.saturating_add(self.micros(at))
    }

    pub(crate) fn epoch(&self) -> Instant {
        self.epoch
    }

    pub(crate) fn next_row(&self) -> u64 {
        self.built.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    pub(crate) fn lost(&self) -> u64 {
        self.shared.lost.load(Ordering::Relaxed)
    }

    pub(crate) fn send(&self, row: Row) {
        match self.rows.try_send(row) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.shared.lost.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn flush(&self, wait: Duration) -> bool {
        let asked = self.shared.asked.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.writer.unpark();
        let began = Instant::now();
        loop {
            if self.shared.done.load(Ordering::Acquire) == asked {
                return true;
            }
            if self.shared.gone.load(Ordering::Acquire) || began.elapsed() >= wait {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.writer.unpark();
        let joined = self.joined.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(joined) = joined {
            let _ = joined.join();
        }
    }
}

fn write_rows(rows: Receiver<Row>, mut file: BufWriter<File>, shared: &Shared, path: &str) {
    let mut line = String::with_capacity(4096);
    let mut flushed = Instant::now();
    let failed = |error: io::Error| {
        tracing::warn!(path, %error, "stopped writing the frame CSV");
        shared.gone.store(true, Ordering::Release);
    };
    loop {
        let asked = shared.asked.load(Ordering::Acquire);
        let stop = shared.stop.load(Ordering::Acquire);
        let mut ended = false;
        loop {
            match rows.try_recv() {
                Ok(row) => {
                    line.clear();
                    format_row(&row, &mut line);
                    if let Err(error) = file.write_all(line.as_bytes()) {
                        return failed(error);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    ended = true;
                    break;
                }
            }
        }
        let due = asked != shared.done.load(Ordering::Relaxed) || flushed.elapsed() >= FLUSH_EVERY;
        if stop || ended || due {
            if let Err(error) = file.flush() {
                return failed(error);
            }
            flushed = Instant::now();
            shared.done.store(asked, Ordering::Release);
        }
        if stop || ended {
            shared.gone.store(true, Ordering::Release);
            return;
        }
        std::thread::park_timeout(SLEEP);
    }
}

static ON: OnceLock<Option<Bench>> = OnceLock::new();

static RUNNING: AtomicBool = AtomicBool::new(false);

pub(crate) fn init(now: Instant) -> Option<&'static Bench> {
    ON.get_or_init(|| {
        let path = std::env::var_os("LEILA_BENCH_CSV").filter(|v| !v.is_empty())?;
        let path = Path::new(&path);
        match Bench::start(path, now) {
            Ok(bench) => {
                tracing::info!(
                    path = %path.display(),
                    columns = COLUMNS.len(),
                    "frame CSV: a row for every frame presented"
                );
                RUNNING.store(true, Ordering::Relaxed);
                Some(bench)
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "cannot create frame CSV");
                None
            }
        }
    })
    .as_ref()
}

pub(crate) fn get() -> Option<&'static Bench> {
    ON.get().and_then(Option::as_ref)
}

#[inline]
pub(crate) fn on() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

pub(crate) struct PipelineWaits {
    waited_us: AtomicU64,
    without_pipeline: AtomicU64,
}

impl PipelineWaits {
    const fn new() -> Self {
        Self { waited_us: AtomicU64::new(0), without_pipeline: AtomicU64::new(0) }
    }

    pub(crate) fn record(&self, waited: Duration, ready: bool) {
        self.waited_us.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        if !ready {
            self.without_pipeline.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn set_totals(&self, row: &mut Row) {
        row.set(C::PipeWaitMs, self.waited_us.load(Ordering::Relaxed));
        row.set(C::PipeWaitsWithoutPipeline, self.without_pipeline.load(Ordering::Relaxed));
    }
}

pub(crate) static PIPELINE_WAITS: PipelineWaits = PipelineWaits::new();

pub(crate) struct TitleClock {
    entered: AtomicU64,
    presents: AtomicU64,
    interval_us: AtomicU64,
    held_us: AtomicU64,
}

impl TitleClock {
    pub(crate) const fn new() -> TitleClock {
        TitleClock {
            entered: AtomicU64::new(0),
            presents: AtomicU64::new(0),
            interval_us: AtomicU64::new(0),
            held_us: AtomicU64::new(0),
        }
    }

    pub(crate) fn enter(&self, now_us: u64) {
        let at = now_us.saturating_add(1);
        let last = self.entered.swap(at, Ordering::Relaxed);
        if last != 0 {
            self.interval_us.fetch_add(at.saturating_sub(last), Ordering::Relaxed);
        }
        self.presents.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn leave(&self, entered_us: u64, now_us: u64) {
        self.held_us.fetch_add(now_us.saturating_sub(entered_us), Ordering::Relaxed);
    }

    pub(crate) fn totals(&self) -> [u64; 3] {
        [&self.presents, &self.interval_us, &self.held_us].map(|a| a.load(Ordering::Relaxed))
    }
}

pub(crate) static TITLE: TitleClock = TitleClock::new();

pub(crate) struct TitlePresent {
    bench: &'static Bench,
    entered_us: u64,
}

impl TitlePresent {
    pub(crate) fn enter() -> Option<TitlePresent> {
        let bench = get()?;
        let entered_us = bench.micros(Instant::now());
        TITLE.enter(entered_us);
        Some(TitlePresent { bench, entered_us })
    }
}

impl Drop for TitlePresent {
    fn drop(&mut self) {
        TITLE.leave(self.entered_us, self.bench.micros(Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_is_the_documented_column_list() {
        assert_eq!(
            header(),
            "present,host_row,pace_frame,unix_us,elapsed_ms,frame_ms,present_call_ms,\
             present_status,rows_lost,\
             tag_present,tag_seg,tag_x,tag_y,tag_z,tag_heading,tag_speed,tag_spare,tag_seq,\
             title_presents,title_interval_ms,title_in_present_ms,\
             submit_before_prep_ms,prep_ms,copies_ms,copies_mb,tex_refresh_ms,\
             tex_refresh_read_mb,copyback_ms,copyback_mb,\
             worked_ms,waited_card_ms,card_idle_ms,card_idle_behind_ms,card_idle_open_ms,\
             settles,settle_ms,\
             card_lists_ms,card_lists,card_sync_ms,card_check_ms,card_read_upto_present,\
             draws,dispatches,dropped,drop_not_made,drop_refused,drop_left_out,drop_bind,\
             drop_other,\
             pipe_queued,pipe_made,pipe_made_ms,pipe_loaded,pipe_loaded_ms,pipe_wait_ms,\
             pipe_waits_without_pipeline,\
             compile_put_off,shader_misses,shader_hits,\
             tex_pass_ms,tex_passes,tex_census_pace,tex_queue,tex_due,tex_due_layer_late,\
             tex_due_title_late,tex_held_now,\
             tex_queue_title_mem,tex_partial,tex_oldest_due_frames,tex_uploaded,tex_uploaded_mb,\
             tex_served_first_look,tex_served_first_look_due_frames,tex_served_after_absent,\
             tex_served_after_absent_write_frames,\
             tex_held_room,tex_held_room_mb,tex_pass_cut,tex_pass_left,tex_let_go,tex_let_go_mb,\
             tex_remade,tex_remade_mb,\
             tex_made,tex_streamed_out,lvl_left_empty,lvl_requeued,\
             vram_used_mb,vram_age_ms,vram_budget_mb,shared_used_mb,shared_budget_mb,\
             tex_line_mb,tex_weighed_mb,room,\
             host_tex_copies_mb,title_copies_mb,staging_mb,proc_private_mb,proc_ws_mb,\
             sys_avail_phys_mb,sys_commit_left_mb,sys_commit_limit_mb,host_pressured,\
             upload_refused,alloc_failed,\
             idle_let_go_runs,idle_let_go_ms,events_lost"
        );
        let docs = include_str!("bench.rs");
        for &(name, ..) in COLUMNS {
            assert!(
                docs.lines().any(|l| l.starts_with("//! | ") && l.contains(name)),
                "{name} is not in the doc table"
            );
        }
        assert_eq!(COLUMNS[C::EventsLost as usize].0, "events_lost");
        assert_eq!(COLUMNS[C::TagSeq as usize].0, "tag_seq");
        assert_eq!(COLUMNS.len(), C::EventsLost as usize + 1);
    }

    #[test]
    fn pipeline_waits_add_to_the_interval_where_they_complete() {
        let waits = PipelineWaits::new();
        let mut previous = Row::EMPTY;
        waits.set_totals(&mut previous);

        waits.record(Duration::from_micros(1_250), true);
        waits.record(Duration::from_micros(2_000), false);
        let mut row = Row::EMPTY;
        waits.set_totals(&mut row);
        deltas(&mut row, &mut previous);
        assert_eq!(row.get(C::PipeWaitMs), Some(3_250));
        assert_eq!(row.get(C::PipeWaitsWithoutPipeline), Some(1));

        let mut next = Row::EMPTY;
        waits.set_totals(&mut next);
        deltas(&mut next, &mut previous);
        assert_eq!(next.get(C::PipeWaitMs), Some(0));
        assert_eq!(next.get(C::PipeWaitsWithoutPipeline), Some(0));
    }

    #[test]
    fn deltas_follow_totals_and_a_total_that_went_back_writes_zero() {
        let mut prev = Row::EMPTY;
        prev.set(C::Draws, 10);
        prev.set(C::PrepMs, 1_000);
        let mut cur = Row::EMPTY;
        cur.set(C::Draws, 14);
        cur.set(C::PrepMs, 900);
        cur.set(C::TexQueue, 77);
        deltas(&mut cur, &mut prev);
        assert_eq!(cur.get(C::Draws), Some(4));
        assert_eq!(cur.get(C::PrepMs), Some(0), "no huge number");
        assert_eq!(cur.get(C::TexQueue), Some(77));
        assert_eq!(prev.get(C::PrepMs), Some(1_000), "the base stays the larger total");
        let mut next = Row::EMPTY;
        next.set(C::Draws, 20);
        next.set(C::PrepMs, 1_250);
        deltas(&mut next, &mut prev);
        assert_eq!(next.get(C::Draws), Some(6));
        assert_eq!(next.get(C::PrepMs), Some(250));
        prev.set(C::CopiesMs, u64::MAX - 4);
        let mut wrapped = Row::EMPTY;
        wrapped.set(C::CopiesMs, 5);
        deltas(&mut wrapped, &mut prev);
        assert_eq!(wrapped.get(C::CopiesMs), Some(10));
        let mut fresh = Row::EMPTY;
        fresh.set(C::CardListsMs, 5_000);
        let mut base = Row::EMPTY;
        deltas(&mut fresh, &mut base);
        assert_eq!(fresh.get(C::CardListsMs), None);
        assert_eq!(base.get(C::CardListsMs), Some(5_000));
    }

    #[test]
    fn cells_are_written_in_their_units_and_unknown_ones_empty() {
        let mut row = Row::EMPTY;
        row.set(C::Present, 42);
        row.set(C::ElapsedMs, 12_000_499);
        row.set(C::FrameMs, 1_500);
        row.set(C::PresentCallMs, 2_005);
        row.set(C::CopiesMb, 1_250_000);
        row.set(C::TagX, (-1.5f32).to_bits() as u64);
        let mut line = String::new();
        format_row(&row, &mut line);
        let cells: Vec<&str> = line.trim_end().split(',').collect();
        assert_eq!(cells.len(), COLUMNS.len());
        assert_eq!(cells[C::Present as usize], "42");
        assert_eq!(cells[C::ElapsedMs as usize], "12.000");
        assert_eq!(cells[C::FrameMs as usize], "0.002");
        assert_eq!(cells[C::PresentCallMs as usize], "2.005");
        assert_eq!(cells[C::CopiesMb as usize], "1.3");
        assert_eq!(cells[C::TagX as usize], "-1.5");
        assert_eq!(cells[C::HostRow as usize], "");
        assert!(line.ends_with('\n'));
    }

    #[test]
    fn the_writer_drains_and_flushes_and_never_overwrites_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.csv");
        let start = Instant::now();
        let bench = Bench::start(&path, start).unwrap();
        assert!(Bench::start(&path, start).is_err(), "create_new refuses an existing file");
        for n in 1..=3 {
            let mut row = Row::EMPTY;
            row.set(C::Present, n);
            bench.send(row);
        }
        assert!(bench.flush(Duration::from_secs(10)));
        let csv = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], header());
        assert!(lines[3].starts_with("3,"));
        assert_eq!(bench.lost(), 0);
        assert_eq!(bench.unix_us(start + Duration::from_micros(250)), bench.epoch_unix_us + 250);
        assert_eq!(bench.micros(start.checked_sub(Duration::from_millis(1)).unwrap_or(start)), 0);
        drop(bench);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), csv);
    }

    #[test]
    fn rows_past_a_full_channel_are_counted_lost_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.csv");
        let bench = Bench::start(&path, Instant::now()).unwrap();
        let began = Instant::now();
        let sent = ROWS_QUEUED as u64 * 4;
        for n in 0..sent {
            let mut row = Row::EMPTY;
            row.set(C::Present, n);
            bench.send(row);
        }
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(bench.lost() > 0, "the channel filled");
        assert!(bench.flush(Duration::from_secs(10)));
        let written = std::fs::read_to_string(&path).unwrap().lines().count() as u64 - 1;
        assert_eq!(written + bench.lost(), sent, "every row is written or counted");
    }

    #[test]
    fn the_title_clock_sums_intervals_and_time_inside() {
        let clock = TitleClock::new();
        clock.enter(1_000);
        clock.leave(1_000, 1_400);
        clock.enter(17_000);
        clock.leave(17_000, 17_250);
        clock.enter(33_000);
        assert_eq!(clock.totals(), [3, 32_000, 650]);
        clock.leave(40_000, 39_000);
        assert_eq!(clock.totals()[2], 650);
    }

    #[test]
    fn with_the_switch_unset_nothing_is_set_up() {
        assert!(get().is_none());
        assert!(!on(), "the producers' stores for the record stay off");
        assert!(TitlePresent::enter().is_none());
        assert_eq!(TITLE.totals(), [0, 0, 0]);
    }
}
