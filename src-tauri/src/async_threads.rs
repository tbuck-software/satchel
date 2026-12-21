//! The threads that poll Satchel's futures.
//!
//! In an unoptimized build every `poll` of a nested `async fn` reserves stack
//! for the futures it creates, and the mail sync nests deep. On a Pixel, a
//! debug build had used 1.4 MB of a tokio worker's 2 MiB stack by the time an
//! IDLE connection verified its certificate. A sync run went further, and the
//! JVM threw `StackOverflowError` when the certificate check entered Java.
//! The `:notification_actions` process polled the same sync on a Kotlin
//! dispatcher thread (1 MiB) and died with SIGSEGV. Release builds need far
//! less, but nothing bounds how deep the sync nests, so every thread that
//! polls it gets the stack a process's main thread has.
//!
//! The reservation is address space: pages are committed only once a thread
//! touches them.

/// Stack for every thread that polls Satchel's futures, the size Linux and
/// Android give a process's main thread.
pub const ASYNC_THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// A multi-thread runtime whose workers and blocking threads get
/// [`ASYNC_THREAD_STACK_BYTES`].
pub fn multi_thread() -> tokio::runtime::Builder {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder
        .enable_all()
        .thread_stack_size(ASYNC_THREAD_STACK_BYTES);
    builder
}

/// Gives Tauri (commands, `async_runtime::spawn`) a runtime built by
/// [`multi_thread`]. Call before anything touches `tauri::async_runtime`;
/// later calls in the same process do nothing.
pub fn install_for_tauri() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let runtime = multi_thread()
            .build()
            .expect("failed to build the async runtime");
        tauri::async_runtime::set(runtime.handle().clone());
        // Tauri keeps only the handle; the runtime lives as long as the process.
        std::mem::forget(runtime);
    });
}

/// Runs the future `work` builds to completion inside a fresh runtime with
/// `worker_threads` workers, on a thread with [`ASYNC_THREAD_STACK_BYTES`],
/// blocking the calling thread.
///
/// `Runtime::block_on` on the caller would poll the future on the caller's
/// stack. For a JNI entry point that is a JVM thread with 1 MiB, whatever
/// this crate needs. The future is built on the new thread, so it need not be
/// `Send`; a panic in it comes back as an error instead of unwinding into the
/// JVM.
pub fn block_on_large_stack<F, Fut>(worker_threads: usize, work: F) -> Result<Fut::Output, String>
where
    F: FnOnce() -> Fut + Send,
    Fut: std::future::Future,
    Fut::Output: Send,
{
    let runtime = multi_thread()
        .worker_threads(worker_threads)
        .build()
        .map_err(|error| error.to_string())?;
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("satchel-block-on".into())
            .stack_size(ASYNC_THREAD_STACK_BYTES)
            .spawn_scoped(scope, || runtime.block_on(work()))
            .map_err(|error| error.to_string())?
            .join()
            .map_err(|panic| {
                let message = panic
                    .downcast_ref::<&str>()
                    .map(|message| message.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_default();
                format!("background work panicked: {message}")
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A future that needs more stack than a 2 MiB thread has. It must run
    /// on a large stack, not on the (small) thread that asked for it.
    #[test]
    fn work_runs_off_the_calling_thread_on_a_large_stack() {
        fn deep(depth: usize) -> usize {
            let mut frame = [0u8; 16 * 1024];
            frame[depth % frame.len()] = 1;
            let below = if depth == 0 { 0 } else { deep(depth - 1) };
            std::hint::black_box(&frame)
                .iter()
                .map(|&b| b as usize)
                .sum::<usize>()
                + below
        }

        let caller = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| {
                block_on_large_stack(1, || async {
                    // About 4 MiB of frames: more than tokio's default stack.
                    (std::thread::current().id(), deep(256))
                })
            })
            .unwrap();
        let caller_id = caller.thread().id();
        let (worker_id, sum) = caller.join().unwrap().unwrap();
        assert_ne!(worker_id, caller_id);
        assert_eq!(sum, 257);
    }

    #[test]
    fn a_panic_in_the_work_comes_back_as_an_error() {
        let result = block_on_large_stack(1, || async {
            if std::hint::black_box(true) {
                panic!("boom");
            }
        });
        assert_eq!(result.unwrap_err(), "background work panicked: boom");
    }
}
