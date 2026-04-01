use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicPtr, Ordering};

/// A wait-free reusable channel that can be used to send and receive values between threads.
/// Uses double-buffering with atomic pointer swaps for lock-free communication.
///
/// Designed for single-producer, single-consumer (SPSC) use.
pub struct AtomicChannel<T> {
    values: [UnsafeCell<Option<T>>; 2],
    index: UnsafeCell<usize>,
    ptr: AtomicPtr<T>
}

unsafe impl<T: Send> Send for AtomicChannel<T> {}
unsafe impl<T: Send> Sync for AtomicChannel<T> {}

impl<T> AtomicChannel<T> {
    /// Creates a new `AtomicChannel`.
    pub fn new() -> Self {
        AtomicChannel {
            values: [UnsafeCell::new(None), UnsafeCell::new(None)],
            index: UnsafeCell::new(0),
            ptr: AtomicPtr::new(std::ptr::null_mut())
        }
    }

    /// Returns a reader for the channel.
    pub fn get_reader(&self) -> AtomicChannelReader<'_, T> {
        AtomicChannelReader {
            channel: self
        }
    }

    /// Returns a writer for the channel.
    pub fn get_writer(&self) -> AtomicChannelWriter<'_, T> {
        AtomicChannelWriter {
            channel: self
        }
    }
}

/// A reader for the `AtomicChannel`.
pub struct AtomicChannelReader<'a, T> {
    channel: &'a AtomicChannel<T>
}

impl<T> AtomicChannelReader<'_, T> {
    /// Receives a value from the channel.
    /// Returns the value if the channel is non-empty, `None` otherwise.
    /// The value is moved out of the channel.
    pub fn recv(&self) -> Option<T> {
        let val = self.channel.ptr.swap(std::ptr::null_mut(), Ordering::Acquire);
        if val.is_null() {
            return None;
        }
        // Safety: the pointer came from one of our UnsafeCell slots, and the atomic swap
        // ensures only one thread can access this value. We take ownership by calling .take().
        unsafe {
            let slot = if val == (*self.channel.values[0].get()).as_mut().map_or(std::ptr::null_mut(), |v| v as *mut T) {
                &self.channel.values[0]
            } else {
                &self.channel.values[1]
            };
            (*slot.get()).take()
        }
    }
}

unsafe impl<T: Send> Send for AtomicChannelReader<'_, T> {}

/// A writer for the `AtomicChannel`.
pub struct AtomicChannelWriter<'a, T> {
    channel: &'a AtomicChannel<T>
}

impl<T> AtomicChannelWriter<'_, T> {
    /// Sends a value to the channel.
    /// Returns `true` if the value was sent successfully, `false` if the channel is full.
    pub fn send(&self, value: T) -> bool {
        if !self.channel.ptr.load(Ordering::Acquire).is_null() {
            return false;
        }
        // Safety: only the writer accesses `index` and the values slots for writing.
        // The reader only accesses through the atomic pointer after we publish via store/Release.
        unsafe {
            let index = *self.channel.index.get();
            let slot = &self.channel.values[index];
            *slot.get() = Some(value);
            let ptr = (*slot.get()).as_mut().unwrap() as *mut T;
            self.channel.ptr.store(ptr, Ordering::Release);
            *self.channel.index.get() = (index + 1) % 2;
        }
        true
    }
}

unsafe impl<T: Send> Send for AtomicChannelWriter<'_, T> {}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use super::*;

    #[test]
    fn basics() {
        let channel = AtomicChannel::<i32>::new();
        let reader = channel.get_reader();
        let writer = channel.get_writer();

        assert_eq!(writer.send(123), true);
        assert_eq!(reader.recv(), Some(123));
        assert_eq!(reader.recv(), None);
    }

    #[test]
    #[ignore] // Long-running benchmark; run with `cargo test -- --ignored`
    fn benchmark_channel() {
        let running = AtomicBool::new(true);
        // Leak to get 'static lifetime for thread spawning
        let channel: &'static _ = Box::leak(Box::new(AtomicChannel::<i32>::new()));

        let reader = channel.get_reader();
        let reader_running = unsafe{ AtomicBool::from_ptr(running.as_ptr()) };
        let t1 = std::thread::spawn(move || {
            let mut total_nanoseconds_reading = 0;
            let mut total_reads = 0;
            while reader_running.load(Ordering::Relaxed) {
                let start = std::time::Instant::now();
                let _result = reader.recv();
                let duration = start.elapsed();
                total_nanoseconds_reading += duration.as_nanos();
                total_reads += 1;
            }
            (total_nanoseconds_reading, total_reads)
        });

        let writer = channel.get_writer();
        let writer_running = unsafe{ AtomicBool::from_ptr(running.as_ptr()) };
        let t2 = std::thread::spawn(move || {
            let mut total_nanoseconds_writing = 0;
            let mut total_writes = 0;
            while writer_running.load(Ordering::Relaxed) {
                let start = std::time::Instant::now();
                let _result = writer.send(112341234);
                let duration = start.elapsed();
                total_nanoseconds_writing += duration.as_nanos();
                total_writes += 1;
            }
            (total_nanoseconds_writing, total_writes)
        });

        std::thread::sleep(std::time::Duration::from_secs(10));

        running.store(false, Ordering::Relaxed);

        let (total_nanoseconds_reading, total_reads) = t1.join().unwrap();
        let (total_nanoseconds_writing, total_writes) = t2.join().unwrap();

        println!("Average time to read: {} ns, total reads: {}", total_nanoseconds_reading / total_reads, total_reads);
        println!("Average time to write: {} ns, total writes: {}", total_nanoseconds_writing / total_writes, total_writes);
    }
}
