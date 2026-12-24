use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

use super::{Shadow, compare};
use crate::flip;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COMPARE_LATER");
        if on {
            tracing::info!("buffer objects: compared after their close by a thread of ours (LEILA_COMPARE_LATER=1)");
        }
        on
    });
    configured != flip::on(flip::COMPARE_LATER)
}

fn small_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COMPARE_SMALL");
        if on {
            tracing::info!("buffer objects: small ones are asked about with those near them (LEILA_COMPARE_SMALL=1)");
        }
        on
    });
    configured != flip::on(flip::COMPARE_SMALL)
}

#[inline]
pub(super) fn wanted() -> bool {
    on() && !NO_THREAD.load(Ordering::Relaxed)
}

struct Job {
    shadow: Arc<Shadow>,
    number: u64,
}

struct Queue {
    jobs: Vec<Job>,
    running: Vec<(usize, u64)>,
    next: u64,
    started: bool,
    asleep: bool,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    jobs: Vec::new(),
    running: Vec::new(),
    next: 0,
    started: false,
    asleep: false,
});
static MORE: Condvar = Condvar::new();
static DONE: Condvar = Condvar::new();
static PENDING: AtomicUsize = AtomicUsize::new(0);
static NO_THREAD: AtomicBool = AtomicBool::new(false);

#[inline]
pub(super) fn wait() -> bool {
    PENDING.load(Ordering::Acquire) != 0
}

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

fn key(shadow: &Shadow) -> usize {
    shadow
        .uploaded
        .as_ref()
        .map_or(0, |object| Arc::as_ptr(object) as usize)
}

impl Queue {
    fn take(&mut self, of: impl Fn(&Job) -> bool) -> Vec<Job> {
        let (taken, left) = std::mem::take(&mut self.jobs).into_iter().partition(of);
        self.jobs = left;
        self.running
            .extend(taken.iter().map(|job| (key(&job.shadow), job.number)));
        taken
    }

    fn worth(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| job.shadow.len as usize >= compare::WATCH_LEAST)
    }
}

struct Running(u64);

impl Drop for Running {
    fn drop(&mut self) {
        let mut q = queue();
        if let Some(i) = q.running.iter().position(|r| r.1 == self.0) {
            q.running.swap_remove(i);
            PENDING.fetch_sub(1, Ordering::Release);
        }
        drop(q);
        DONE.notify_all();
    }
}

#[derive(Clone, Copy)]
enum By {
    Thread,
    Lock,
    Submission,
}

fn run(batch: Vec<Job>, by: By) {
    let which = match by {
        By::Thread => compare::Count::ByThread,
        By::Lock => compare::Count::ByLock,
        By::Submission => compare::Count::BySubmission,
    };
    compare::count(which, batch.len() as u64);
    let mut running: Vec<Running> = batch.iter().map(|job| Running(job.number)).collect();
    running.reverse();
    let shadows: Vec<&Shadow> = batch.iter().map(|job| &*job.shadow).collect();
    let answers = compare::ask_together(&shadows);
    for (job, answer) in batch.iter().zip(answers) {
        super::owned_upload_answered(&job.shadow, super::Upload::Written, answer);
        drop(running.pop());
    }
}

pub(super) fn leave(shadow: &Arc<Shadow>) -> bool {
    let large = shadow.len as usize >= compare::WATCH_LEAST;
    if !(large || small_on()) {
        return false;
    }
    if shadow
        .bufobj_mirror
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_none()
    {
        return false;
    }
    let mut q = queue();
    if !q.started {
        q.started = true;
        if let Err(e) = std::thread::Builder::new()
            .name("leila-compare".into())
            .spawn(work)
        {
            tracing::warn!("buffer objects: no thread to compare them after their close: {e}");
            NO_THREAD.store(true, Ordering::Relaxed);
            return false;
        }
    }
    let number = q.next;
    q.next += 1;
    q.jobs.push(Job {
        shadow: shadow.clone(),
        number,
    });
    PENDING.fetch_add(1, Ordering::Release);
    let wake = large && std::mem::take(&mut q.asleep);
    drop(q);
    if wake {
        MORE.notify_one();
    }
    compare::left(large);
    true
}

fn work() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    crate::host::frame_thread();
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    loop {
        let batch = {
            let mut q = queue();
            while !q.worth() {
                q.asleep = true;
                q = MORE.wait(q).unwrap_or_else(|e| e.into_inner());
            }
            q.asleep = false;
            q.take(|_| true)
        };
        run(batch, By::Thread);
    }
}

pub(super) fn settle(object: &Arc<crate::bufobj::Object>) {
    if !wait() {
        return;
    }
    let object = Arc::as_ptr(object) as usize;
    let mut q = queue();
    let batch = q.take(|job| key(&job.shadow) == object);
    if !batch.is_empty() {
        drop(q);
        run(batch, By::Lock);
        q = queue();
    }
    if q.running.iter().any(|r| r.0 == object) {
        let waiting = std::time::Instant::now();
        while q.running.iter().any(|r| r.0 == object) {
            q = DONE.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        compare::count(
            compare::Count::LockWaitNs,
            waiting.elapsed().as_nanos() as u64,
        );
    }
}

pub(super) fn settle_all() {
    if !wait() {
        return;
    }
    let mut q = queue();
    let before = q.next;
    let batch = q.take(|_| true);
    if !batch.is_empty() {
        drop(q);
        run(batch, By::Submission);
        q = queue();
    }
    if q.running.iter().any(|r| r.1 < before) {
        let waiting = std::time::Instant::now();
        while q.running.iter().any(|r| r.1 < before) {
            q = DONE.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        compare::count(
            compare::Count::SubmissionWaitNs,
            waiting.elapsed().as_nanos() as u64,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_none_is_left_and_a_job_counts_until_it_is_dropped() {
        assert!(!on() && !small_on() && !wanted() && !wait());
        let q = queue();
        settle_all();
        drop(q);
        PENDING.fetch_add(2, Ordering::Release);
        {
            let mut q = queue();
            q.running.push((0x10, u64::MAX - 1));
            q.running.push((0x20, u64::MAX));
        }
        settle_all();
        let first = Running(u64::MAX - 1);
        let waits = std::thread::spawn(|| {
            let mut q = queue();
            while q.running.iter().any(|r| r.0 == 0x10) {
                q = DONE.wait(q).unwrap_or_else(|e| e.into_inner());
            }
            q.running.len()
        });
        drop(first);
        assert_eq!(waits.join().unwrap(), 1);
        drop(Running(u64::MAX));
        assert!(queue().running.is_empty());
        assert_eq!(PENDING.load(Ordering::Acquire), 0);
    }
}
