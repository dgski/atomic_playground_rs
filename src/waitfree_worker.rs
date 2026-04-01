use std::sync::atomic::{AtomicBool, Ordering};

use crate::waitfree_queue::*;

/// Wrapper to send a raw pointer across threads.
/// Safety: caller must ensure the pointed-to data lives long enough.
struct SendPtr<T>(*const T);
unsafe impl<T> Send for SendPtr<T> {}
unsafe impl<T> Sync for SendPtr<T> {}

impl<T> SendPtr<T> {
    /// Safety: pointer must still be valid.
    unsafe fn as_ref(&self) -> &T {
        &*self.0
    }
}

type TaskFn = Box<dyn FnOnce() + Send>;
type TaskQueue = WaitFreeQueue<TaskFn, 1024>;

pub struct WaitFreeWorker {
    task_queue: Box<TaskQueue>,
    callback_queue: Box<TaskQueue>,
    running: Box<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>
}

impl WaitFreeWorker {
    /// Creates a new `WaitFreeWorker`.
    pub fn new() -> Self {
        let running = Box::new(AtomicBool::new(true));
        let task_queue = Box::new(TaskQueue::new());
        let callback_queue = Box::new(TaskQueue::new());

        // Safety: We use raw pointers to share the queue and running flag with the worker
        // thread. The Drop impl ensures the thread is joined before these are deallocated.
        let running_ptr = SendPtr(&*running as *const AtomicBool);
        let task_queue_ptr = SendPtr(&*task_queue as *const TaskQueue);

        let thread = std::thread::spawn(move || {
            let task_reader = unsafe { task_queue_ptr.as_ref() }.reader();
            let running = unsafe { running_ptr.as_ref() };

            while running.load(Ordering::Relaxed) {
                if let Some(task) = task_reader.try_read() {
                    task();
                }
            }
            // Drain remaining tasks before exiting
            while let Some(task) = task_reader.try_read() {
                task();
            }
        });

        WaitFreeWorker {
            task_queue,
            callback_queue,
            running,
            thread: Some(thread)
        }
    }

    pub fn schedule_task<T: Send + 'static>(&self, task: Box<dyn FnOnce() -> T + Send>, callback: Box<dyn FnOnce(T) + Send>) -> bool {
        // Safety: callback_queue pointer is valid because Drop joins the thread before deallocation.
        let callback_queue_ptr = SendPtr(&*self.callback_queue as *const TaskQueue);

        let task_writer = self.task_queue.writer();
        task_writer.try_write(Box::new(move || {
            let result = task();
            let callback_writer = unsafe { callback_queue_ptr.as_ref() }.writer();
            let _ = callback_writer.try_write(Box::new(move || {
                callback(result);
            }));
        }))
    }

    pub fn run_callbacks(&self) {
        let callback_reader = self.callback_queue.reader();
        while let Some(cb) = callback_reader.try_read() {
            cb();
        }
    }
}

impl Drop for WaitFreeWorker {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().expect("Worker thread panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    #[test]
    fn test_wait_free_worker() {
        let worker = WaitFreeWorker::new();
        let flag = Arc::new(AtomicUsize::new(0));
        let flag_clone = flag.clone();
        worker.schedule_task(Box::new(move || {
            42
        }), Box::new(move |val: i32| {
            flag_clone.store(val as usize, Ordering::Relaxed);
        }));
        std::thread::sleep(std::time::Duration::from_millis(100));
        worker.run_callbacks();
        assert_eq!(flag.load(Ordering::Relaxed), 42);
    }

    #[test]
    #[ignore] // Long-running benchmark; run with `cargo test -- --ignored`
    fn benchmark_worker() {
        let unoptimize = Arc::new(AtomicUsize::new(0));
        const ITERATIONS: u128 = 1000000;
        let mut total_posting_nanoseconds = 0;
        let mut total_polling_nanoseconds = 0;
        let worker = WaitFreeWorker::new();
        for _ in 0..ITERATIONS {
            {
                let unopt = unoptimize.clone();
                let t1 = std::time::Instant::now();
                worker.schedule_task(Box::new(move || {
                    let mut v = Vec::new();
                    for i in 0..1000000 {
                        v.push(i);
                    }
                    v
                }), Box::new(move |v: Vec<i32>| {
                    unopt.store(v.len(), Ordering::Relaxed);
                }));
                let t2 = std::time::Instant::now();
                total_posting_nanoseconds += t2.duration_since(t1).as_nanos();
            }
            {
                let t1 = std::time::Instant::now();
                worker.run_callbacks();
                let t2 = std::time::Instant::now();
                total_polling_nanoseconds += t2.duration_since(t1).as_nanos();
            }
        }

        std::thread::sleep(std::time::Duration::from_secs(10));
        worker.run_callbacks();

        println!("unoptimize: {}", unoptimize.load(Ordering::Relaxed));
        println!("average posting time: {} ns", total_posting_nanoseconds / ITERATIONS);
        println!("average polling time: {} ns", total_polling_nanoseconds / ITERATIONS);
    }
}
