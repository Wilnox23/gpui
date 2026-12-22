use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    ffi::{c_int, c_void},
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use gpui::{
    PlatformDispatcher, Priority, PriorityQueueReceiver, PriorityQueueSender, RunnableVariant,
    profiler,
};

/// How long main-thread tasks may run before input and frames get their turn.
const MAIN_BUDGET: Duration = Duration::from_millis(6);

pub(crate) struct AndroidDispatcher {
    main_sender: PriorityQueueSender<RunnableVariant>,
    background_sender: PriorityQueueSender<RunnableVariant>,
    timers: Arc<Timers>,
    wake_fd: c_int,
    main_thread_id: thread::ThreadId,
}

struct MainQueue {
    receiver: PriorityQueueReceiver<RunnableVariant>,
    wake_fd: c_int,
}

#[derive(Default)]
struct Timers {
    queue: Mutex<BinaryHeap<Reverse<Timer>>>,
    changed: Condvar,
}

struct Timer {
    due: Instant,
    sequence: usize,
    runnable: RunnableVariant,
}

impl PartialEq for Timer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Timer {}
impl PartialOrd for Timer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Timer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.due, self.sequence).cmp(&(other.due, other.sequence))
    }
}

fn run(runnable: RunnableVariant) {
    let location = runnable.metadata().location;
    let spawned = runnable.metadata().spawned;
    profiler::update_running_task(spawned, location);
    runnable.run();
    profiler::save_task_timing();
}

impl AndroidDispatcher {
    /// Must be called on the UI thread, whose looper then runs the main-thread tasks.
    pub(crate) fn new() -> anyhow::Result<Self> {
        let (main_sender, main_receiver) = PriorityQueueReceiver::new();
        let (background_sender, background_receiver) = PriorityQueueReceiver::new();

        // SAFETY: plain system calls. The queue is leaked on purpose: like the UI thread and its
        // looper, it lives as long as the process.
        let wake_fd = unsafe {
            let wake_fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            anyhow::ensure!(wake_fd >= 0, "eventfd failed");
            let looper = ndk_sys::ALooper_forThread();
            anyhow::ensure!(!looper.is_null(), "the UI thread has no looper");
            let queue = Box::into_raw(Box::new(MainQueue {
                receiver: main_receiver,
                wake_fd,
            }));
            let added = ndk_sys::ALooper_addFd(
                looper,
                wake_fd,
                ndk_sys::ALOOPER_POLL_CALLBACK as c_int,
                ndk_sys::ALOOPER_EVENT_INPUT as c_int,
                Some(run_main_queue),
                queue.cast(),
            );
            anyhow::ensure!(added == 1, "ALooper_addFd failed");
            wake_fd
        };

        let threads = thread::available_parallelism().map_or(2, |count| count.get().max(2));
        for i in 0..threads {
            let receiver: PriorityQueueReceiver<RunnableVariant> = background_receiver.clone();
            thread::Builder::new()
                .name(format!("Worker-{i}"))
                .spawn(move || receiver.iter().for_each(run))?;
        }

        let timers = Arc::new(Timers::default());
        thread::Builder::new().name("Timer".into()).spawn({
            let timers = timers.clone();
            move || timers.run()
        })?;

        Ok(Self {
            main_sender,
            background_sender,
            timers,
            wake_fd,
            main_thread_id: thread::current().id(),
        })
    }
}

impl Timers {
    fn run(&self) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = Instant::now();
            match queue.peek().map(|Reverse(timer)| timer.due) {
                None => {
                    queue = self
                        .changed
                        .wait(queue)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Some(due) if due > now => {
                    queue = self
                        .changed
                        .wait_timeout(queue, due - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                Some(_) => {
                    if let Some(Reverse(timer)) = queue.pop() {
                        drop(queue);
                        run(timer.runnable);
                        queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                    }
                }
            }
        }
    }
}

fn wake(fd: c_int) {
    let one = 1u64;
    // SAFETY: writes eight bytes from a live u64. It only fails when the counter is full, and then
    // the looper is already awake.
    unsafe { libc::write(fd, (&raw const one).cast(), size_of::<u64>()) };
}

unsafe extern "C" fn run_main_queue(fd: c_int, _events: c_int, data: *mut c_void) -> c_int {
    // SAFETY: `data` is the queue leaked in `new`; only the UI thread's looper calls this.
    let queue = unsafe { &*data.cast::<MainQueue>() };
    let mut count = 0u64;
    // SAFETY: reads eight bytes into a live u64.
    unsafe { libc::read(fd, (&raw mut count).cast(), size_of::<u64>()) };

    let start = Instant::now();
    for runnable in queue.receiver.clone().try_iter().map_while(Result::ok) {
        run(runnable);
        if start.elapsed() > MAIN_BUDGET {
            wake(queue.wake_fd);
            break;
        }
    }
    1
}

impl PlatformDispatcher for AndroidDispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.main_thread_id
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        if let Err(error) = self.background_sender.send(priority, runnable) {
            // Dropping a task cancels it and panics its awaiter.
            std::mem::forget(error);
        }
    }

    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, priority: Priority) {
        match self.main_sender.send(priority, runnable) {
            Ok(()) => wake(self.wake_fd),
            // The task may hold a future that must not be dropped on this thread.
            Err(error) => std::mem::forget(error),
        }
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        static SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        self.timers
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Reverse(Timer {
                due: Instant::now() + duration,
                sequence: SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                runnable,
            }));
        self.timers.changed.notify_one();
    }

    fn spawn_realtime(&self, f: Box<dyn FnOnce() + Send>) {
        // Apps may not use real-time scheduling on Android; this is the closest allowed.
        thread::spawn(move || {
            const URGENT_AUDIO: c_int = -19;
            // SAFETY: changes the calling thread's own niceness; a refusal is harmless.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, URGENT_AUDIO) };
            f();
        });
    }
}
