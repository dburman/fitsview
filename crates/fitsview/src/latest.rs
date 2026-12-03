//! A worker thread that answers only the newest question put to it.
//!
//! Several things in the viewer are asked for far faster than they can be
//! answered while an arrow key is held down: a frame made ready for display,
//! the picture drawn from it. Queueing every request would make the window
//! fall further and further behind the key; answering only the newest keeps it
//! on the frame the user has reached. A request made while another is being
//! worked on replaces any that had not yet started, and the one being worked
//! on finishes and is answered all the same, since it may still be wanted.

use std::sync::{mpsc, Arc, Condvar, Mutex};

/// What wakes whoever is waiting for answers, once one has been sent.
type Waker = Box<dyn Fn() + Send>;

/// What the worker is to do next.
struct Slot<Q> {
    /// The newest request not yet started.
    next: Option<Q>,
    /// False once the owner is dropped, which tells the worker to stop.
    open: bool,
}

/// Answers requests of type `Q` with answers of type `A` on a thread of its
/// own, the newest first and only.
pub struct Latest<Q, A> {
    slot: Arc<(Mutex<Slot<Q>>, Condvar)>,
    results: mpsc::Receiver<A>,
    /// Where an answer made on this thread is sent, when there is no worker.
    here: mpsc::Sender<A>,
    /// The work, kept here too so that it can be done on this thread when the
    /// system would not start another.
    work: Arc<dyn Fn(Q) -> A + Send + Sync>,
    /// Called after each answer is sent, so that a window asleep until
    /// something happens hears of it at once.
    waker: Arc<Mutex<Option<Waker>>>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Requests made and not yet answered.
    outstanding: usize,
}

impl<Q, A> std::fmt::Debug for Latest<Q, A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Latest")
            .field("outstanding", &self.outstanding)
            .field("worker", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl<Q, A> Latest<Q, A>
where
    Q: Send + 'static,
    A: Send + 'static,
{
    /// A worker named `name`, waiting for requests to answer with `work`.
    pub fn new(name: &str, work: impl Fn(Q) -> A + Send + Sync + 'static) -> Self {
        let slot = Arc::new((
            Mutex::new(Slot {
                next: None,
                open: true,
            }),
            Condvar::new(),
        ));
        let (tx, results) = mpsc::channel();
        let here = tx.clone();
        let work: Arc<dyn Fn(Q) -> A + Send + Sync> = Arc::new(work);
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));

        let worker_slot = Arc::clone(&slot);
        let worker_work = Arc::clone(&work);
        let worker_waker = Arc::clone(&waker);
        let worker = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || worker_loop(&worker_slot, &tx, &*worker_work, &worker_waker))
            .ok();
        Self {
            slot,
            results,
            here,
            work,
            waker,
            worker,
            outstanding: 0,
        }
    }

    /// Asks for `request` to be answered, in place of any request the worker
    /// has not yet started.
    ///
    /// Without a worker — the system would not start a thread — it is answered
    /// here and now, which is slow but still right.
    pub fn request(&mut self, request: Q) {
        if self.worker.is_none() {
            log::warn!("no worker thread; answering on this one");
            self.outstanding += 1;
            let _ = self.here.send((self.work)(request));
            return;
        }
        let (lock, cv) = &*self.slot;
        if let Ok(mut slot) = lock.lock() {
            if slot.next.replace(request).is_none() {
                self.outstanding += 1;
            }
        }
        cv.notify_all();
    }

    /// Everything answered since the last call, oldest first. Never blocks.
    pub fn poll(&mut self) -> Vec<A> {
        let mut out = Vec::new();
        while let Ok(answer) = self.results.try_recv() {
            self.outstanding = self.outstanding.saturating_sub(1);
            out.push(answer);
        }
        if self
            .worker
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            // A worker that stopped answers nothing more.
            self.outstanding = 0;
        }
        out
    }

    /// Whether an answer is still to come.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.outstanding > 0
    }

    /// Calls `wake` after each answer is sent from now on.
    ///
    /// For a window that paints only when something happens: without it, an
    /// answer would sit unread until the pointer moved.
    pub fn set_waker(&self, wake: impl Fn() + Send + 'static) {
        if let Ok(mut waker) = self.waker.lock() {
            *waker = Some(Box::new(wake));
        }
    }
}

impl<Q, A> Drop for Latest<Q, A> {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.slot;
            if let Ok(mut slot) = lock.lock() {
                slot.open = false;
                slot.next = None;
            }
            cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// The worker: wait for a request, answer it, send the answer back, wake the
/// owner.
fn worker_loop<Q, A>(
    slot: &Arc<(Mutex<Slot<Q>>, Condvar)>,
    tx: &mpsc::Sender<A>,
    work: &(dyn Fn(Q) -> A + Send + Sync),
    waker: &Mutex<Option<Waker>>,
) {
    let (lock, cv) = &**slot;
    loop {
        let request = {
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            loop {
                if !guard.open {
                    return;
                }
                if let Some(request) = guard.next.take() {
                    break request;
                }
                guard = match cv.wait(guard) {
                    Ok(guard) => guard,
                    Err(_) => return,
                };
            }
        };
        if tx.send(work(request)).is_err() {
            return; // nobody is listening any more
        }
        // After sending, not before: woken first, the owner could look, find
        // nothing, and go back to sleep with the answer still on its way.
        if let Ok(waker) = waker.lock() {
            if let Some(wake) = waker.as_ref() {
                wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// Polls until nothing is outstanding, and returns what came.
    fn drain<Q: Send + 'static, A: Send + 'static>(latest: &mut Latest<Q, A>) -> Vec<A> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut out = Vec::new();
        while Instant::now() < deadline {
            out.extend(latest.poll());
            if !latest.is_busy() {
                return out;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the worker never finished");
    }

    #[test]
    fn a_request_is_answered_off_this_thread() {
        let here = std::thread::current().id();
        let mut latest = Latest::new("test", move |n: u32| (n * 2, std::thread::current().id()));
        latest.request(21);
        assert!(latest.is_busy());
        let answers = drain(&mut latest);
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].0, 42);
        assert_ne!(answers[0].1, here, "the work belongs on the worker");
    }

    #[test]
    fn requests_made_faster_than_they_are_answered_leave_only_the_newest_waiting() {
        let mut latest = Latest::new("test", |n: u32| {
            std::thread::sleep(Duration::from_millis(20));
            n
        });
        for n in 0..20 {
            latest.request(n);
        }
        let answers = drain(&mut latest);
        assert!(answers.len() < 20, "{} answered", answers.len());
        assert_eq!(answers.last(), Some(&19), "the newest is always answered");
    }

    #[test]
    fn the_waker_is_called_once_an_answer_can_be_read() {
        let woken = Arc::new(AtomicUsize::new(0));
        let mut latest = Latest::new("test", |n: u32| n);
        let counter = Arc::clone(&woken);
        let (tx, rx) = mpsc::channel();
        latest.set_waker(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(());
        });
        latest.request(1);
        rx.recv_timeout(Duration::from_secs(10))
            .expect("the waker should have been called");
        // Woken after sending, so the answer is there to be read now.
        assert_eq!(latest.poll(), vec![1]);
        assert_eq!(woken.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_a_busy_worker_does_not_hang() {
        let mut latest = Latest::new("test", |n: u32| {
            std::thread::sleep(Duration::from_millis(50));
            n
        });
        latest.request(1);
        latest.request(2);
        let started = Instant::now();
        drop(latest);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn nothing_asked_means_nothing_owed() {
        let mut latest = Latest::new("test", |n: u32| n);
        assert!(!latest.is_busy());
        assert!(latest.poll().is_empty());
    }
}
