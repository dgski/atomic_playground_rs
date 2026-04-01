use std::cell::UnsafeCell;
use std::{array, sync::atomic::{AtomicUsize, Ordering}};

#[repr(align(64))]
struct CachePadded<T>{
    value: T
}

/// A wait-free bounded SPSC queue for inter-thread communication.
pub struct WaitFreeQueue<T, const SIZE: usize> {
    read_sequence: CachePadded<AtomicUsize>,
    write_sequence: CachePadded<AtomicUsize>,
    // Writer-local cached copy of read_sequence (only accessed by writer)
    read_sequence_cached: UnsafeCell<usize>,
    // Reader-local cached copy of write_sequence (only accessed by reader)
    write_sequence_cached: UnsafeCell<usize>,
    buffer: [UnsafeCell<Option<T>>; SIZE],
}

unsafe impl<T: Send, const SIZE: usize> Send for WaitFreeQueue<T, SIZE> {}
unsafe impl<T: Send, const SIZE: usize> Sync for WaitFreeQueue<T, SIZE> {}

#[inline(always)]
fn get_next_index(value: usize, max: usize) -> usize {
    (value + 1) % max
}

/// A wait-free queue that can be used to send and receive values between threads.
impl<T, const SIZE: usize> WaitFreeQueue<T, SIZE> {

    /// Creates a new `WaitFreeQueue`.
    pub fn new() -> Self {
        WaitFreeQueue {
            buffer: array::from_fn(|_| UnsafeCell::new(None)),
            read_sequence: CachePadded{ value: AtomicUsize::new(0) },
            read_sequence_cached: UnsafeCell::new(0),
            write_sequence: CachePadded{ value: AtomicUsize::new(0) },
            write_sequence_cached: UnsafeCell::new(0),
        }
    }

    /// Returns a writer handle for the queue. Only one writer should exist at a time.
    pub fn writer(&self) -> WaitFreeQueueWriter<'_, T, SIZE> {
        WaitFreeQueueWriter { queue: self }
    }

    /// Returns a reader handle for the queue. Only one reader should exist at a time.
    pub fn reader(&self) -> WaitFreeQueueReader<'_, T, SIZE> {
        WaitFreeQueueReader { queue: self }
    }
}

/// Writer half of a `WaitFreeQueue`.
pub struct WaitFreeQueueWriter<'a, T, const SIZE: usize> {
    queue: &'a WaitFreeQueue<T, SIZE>
}

impl<T, const SIZE: usize> WaitFreeQueueWriter<'_, T, SIZE> {
    /// Tries to write a value to the queue. Returns `false` if the queue is full.
    pub fn try_write(&self, value: T) -> bool {
        let write_index = self.queue.write_sequence.value.load(Ordering::Relaxed);
        let next_write_index = get_next_index(write_index, SIZE);
        // Check if full using cached read_sequence (only do atomic load if cache says full)
        unsafe {
            let cached = &mut *self.queue.read_sequence_cached.get();
            if next_write_index == *cached {
                *cached = self.queue.read_sequence.value.load(Ordering::Acquire);
                if next_write_index == *cached {
                    return false;
                }
            }
            *self.queue.buffer[write_index].get() = Some(value);
        }
        self.queue.write_sequence.value.store(next_write_index, Ordering::Release);
        true
    }
}

unsafe impl<T: Send, const SIZE: usize> Send for WaitFreeQueueWriter<'_, T, SIZE> {}

/// Reader half of a `WaitFreeQueue`.
pub struct WaitFreeQueueReader<'a, T, const SIZE: usize> {
    queue: &'a WaitFreeQueue<T, SIZE>
}

impl<T, const SIZE: usize> WaitFreeQueueReader<'_, T, SIZE> {
    /// Tries to read a value from the queue. Returns `None` if the queue is empty.
    /// The value is moved out of the queue.
    pub fn try_read(&self) -> Option<T> {
        let read_index = self.queue.read_sequence.value.load(Ordering::Relaxed);
        // Check if empty using cached write_sequence
        unsafe {
            let cached = &mut *self.queue.write_sequence_cached.get();
            if read_index == *cached {
                *cached = self.queue.write_sequence.value.load(Ordering::Acquire);
                if read_index == *cached {
                    return None;
                }
            }
            let result = (*self.queue.buffer[read_index].get()).take();
            self.queue.read_sequence.value.store(get_next_index(read_index, SIZE), Ordering::Release);
            result
        }
    }
}

unsafe impl<T: Send, const SIZE: usize> Send for WaitFreeQueueReader<'_, T, SIZE> {}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use super::*;

    #[test]
    fn test_wait_free_queue() {
        let queue = WaitFreeQueue::<i32, 64>::new();
        let reader = queue.reader();
        let writer = queue.writer();
        assert_eq!(reader.try_read(), None);
        assert_eq!(writer.try_write(123), true);
        assert_eq!(reader.try_read(), Some(123));
        assert_eq!(reader.try_read(), None);
    }

    #[test]
    #[ignore] // Long-running benchmark; run with `cargo test -- --ignored`
    fn benchmark_queue() {
        let running = AtomicBool::new(true);
        // Leak to get 'static lifetime for thread spawning
        let queue: &'static _ = Box::leak(Box::new(WaitFreeQueue::<i32, 2048>::new()));

        let reader_running = unsafe{ CachePadded{ value: AtomicBool::from_ptr(running.as_ptr()) } };
        let reader = queue.reader();
        let reader_thread = std::thread::spawn(move || {
            let mut total_nanoseconds_reading = 0;
            let mut total_reads = 0;
            while reader_running.value.load(Ordering::Relaxed) {
                let start = std::time::Instant::now();
                let _result = reader.try_read();
                let duration = start.elapsed();
                total_nanoseconds_reading += duration.as_nanos();
                total_reads += 1;
            }
            (total_nanoseconds_reading, total_reads)
        });

        let writer_running = unsafe{ CachePadded{ value: AtomicBool::from_ptr(running.as_ptr()) } };
        let writer = queue.writer();
        // Keep queue alive (it's leaked, so no drop needed)
        let writer_thread = std::thread::spawn(move || {
            let mut total_nanoseconds_writing = 0;
            let mut total_writes = 0;
            while writer_running.value.load(Ordering::Relaxed) {
                let start = std::time::Instant::now();
                let _result = writer.try_write(112341234);
                let duration = start.elapsed();
                total_nanoseconds_writing += duration.as_nanos();
                total_writes += 1;
            }
            (total_nanoseconds_writing, total_writes)
        });

        std::thread::sleep(std::time::Duration::from_secs(10));
        running.store(false, Ordering::Relaxed);

        let (total_nanoseconds_reading, total_reads) = reader_thread.join().unwrap();
        let (total_nanoseconds_writing, total_writes) = writer_thread.join().unwrap();

        println!("Average time to read: {} ns, total reads: {}", total_nanoseconds_reading / total_reads, total_reads);
        println!("Average time to write: {} ns, total writes: {}", total_nanoseconds_writing / total_writes, total_writes);
    }

    #[test]
    #[ignore] // Long-running benchmark; run with `cargo test -- --ignored`
    fn benchmark_stdsyncchannel() {
        let running = AtomicBool::new(true);
        let (tx, rx) = std::sync::mpsc::channel();

        let reader_running = unsafe{ AtomicBool::from_ptr(running.as_ptr()) };
        let reader_thread = std::thread::spawn(move || {
            let mut total_nanoseconds_reading = 0;
            let mut total_reads = 0;
            while reader_running.load(Ordering::Relaxed) {
                let start = std::time::Instant::now();
                let _result = rx.try_recv();
                let duration = start.elapsed();
                total_nanoseconds_reading += duration.as_nanos();
                total_reads += 1;
            }
            (total_nanoseconds_reading, total_reads)
        });

        let writer_running = unsafe{ AtomicBool::from_ptr(running.as_ptr()) };
        let writer_thread = std::thread::spawn(move || {
            let mut total_nanoseconds_writing = 0;
            let mut total_writes = 0;
            while writer_running.load(Ordering::Relaxed) {
                let start = std::time::Instant::now();
                let _result = tx.send(112341234);
                let duration = start.elapsed();
                total_nanoseconds_writing += duration.as_nanos();
                total_writes += 1;
            }
            (total_nanoseconds_writing, total_writes)
        });

        std::thread::sleep(std::time::Duration::from_secs(10));
        running.store(false, Ordering::Relaxed);

        let (total_nanoseconds_reading, total_reads) = reader_thread.join().unwrap();
        let (total_nanoseconds_writing, total_writes) = writer_thread.join().unwrap();

        println!("Average time to read: {} ns, total reads: {}", total_nanoseconds_reading / total_reads, total_reads);
        println!("Average time to write: {} ns, total writes: {}", total_nanoseconds_writing / total_writes, total_writes);
    }
}
