//! Holds app commands that arrive before `setup` has finished.
//!
//! `setup` builds the main window first, so it paints while the database
//! opens and migrates. On Android the WebView loads in parallel and its first
//! `list_threads` can reach the handler before the pool is managed; Tauri then
//! rejects the call with "state not managed for field `pool`", and the list
//! stays empty until something else reloads it. Each command would need its
//! own retry to survive that, so the handler waits instead: a call that comes
//! early is kept and run, in arrival order, once `setup` has managed every
//! state.
//!
//! On desktop `setup` runs on the thread that delivers IPC, so no command can
//! arrive before the gate opens and the handler runs every call at once.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tauri::ipc::Invoke;
use tauri::Runtime;

type Held = Box<dyn FnOnce() + Send>;

/// Closed until `open`; a closed gate keeps the calls it is handed.
pub struct StartupGate {
    /// `Some` while closed, holding the calls that wait.
    held: Mutex<Option<Vec<Held>>>,
}

impl Default for StartupGate {
    fn default() -> Self {
        Self {
            held: Mutex::new(Some(Vec::new())),
        }
    }
}

impl StartupGate {
    fn held(&self) -> MutexGuard<'_, Option<Vec<Held>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_open(&self) -> bool {
        self.held().is_none()
    }

    /// Runs `call` now if the gate is open, otherwise keeps it for `open`.
    pub fn admit(&self, call: impl FnOnce() + Send + 'static) {
        let mut held = self.held();
        match held.as_mut() {
            Some(waiting) => waiting.push(Box::new(call)),
            None => {
                drop(held);
                call();
            }
        }
    }

    /// Opens the gate and runs what waited, oldest first. Calls admitted
    /// while these run are not held: the gate is already open for them.
    pub fn open(&self) {
        let waiting = self.held().take().unwrap_or_default();
        if !waiting.is_empty() {
            tracing::info!(
                commands = waiting.len(),
                "running commands that arrived during startup"
            );
        }
        for call in waiting {
            call();
        }
    }
}

/// Wraps `generate_handler!` so commands wait for `gate`.
///
/// A held command reports "handled" to Tauri at once. When it finally runs
/// and the handler does not know it, it is rejected with the message Tauri
/// would have sent.
pub fn hold_until_open<R: Runtime>(
    gate: Arc<StartupGate>,
    handler: impl Fn(Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    let handler = Arc::new(handler);
    move |invoke: Invoke<R>| {
        if gate.is_open() {
            return handler(invoke);
        }
        let handler = handler.clone();
        gate.admit(move || {
            let resolver = invoke.resolver.clone();
            let command = invoke.message.command().to_string();
            if !handler(invoke) {
                resolver.reject(format!("Command {command} not found"));
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn recorder() -> (
        Arc<Mutex<Vec<u32>>>,
        impl Fn(u32) -> Box<dyn FnOnce() + Send>,
    ) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        let record = move |n: u32| -> Box<dyn FnOnce() + Send> {
            let sink = sink.clone();
            Box::new(move || sink.lock().unwrap().push(n))
        };
        (log, record)
    }

    #[test]
    fn a_closed_gate_holds_calls_until_it_opens() {
        let gate = StartupGate::default();
        let (log, record) = recorder();
        gate.admit(record(1));
        gate.admit(record(2));
        assert!(log.lock().unwrap().is_empty());
        assert!(!gate.is_open());

        gate.open();
        assert_eq!(*log.lock().unwrap(), vec![1, 2]);
        assert!(gate.is_open());
    }

    #[test]
    fn an_open_gate_runs_calls_at_once() {
        let gate = StartupGate::default();
        gate.open();
        let (log, record) = recorder();
        gate.admit(record(3));
        assert_eq!(*log.lock().unwrap(), vec![3]);
    }

    #[test]
    fn a_call_admitted_while_held_calls_run_is_not_lost() {
        let gate = Arc::new(StartupGate::default());
        let ran = Arc::new(AtomicBool::new(false));
        let (inner_gate, inner_ran) = (gate.clone(), ran.clone());
        gate.admit(move || {
            // A held command that issues another one: the gate is open now,
            // so it must run rather than wait for an `open` that is over.
            inner_gate.admit(move || inner_ran.store(true, Ordering::SeqCst));
        });
        gate.open();
        assert!(ran.load(Ordering::SeqCst));
    }

    #[test]
    fn calls_from_other_threads_wait_too() {
        let gate = Arc::new(StartupGate::default());
        let (log, record) = recorder();
        std::thread::scope(|scope| {
            for n in 0..4 {
                let (gate, call) = (gate.clone(), record(n));
                scope.spawn(move || gate.admit(call));
            }
        });
        assert!(log.lock().unwrap().is_empty());
        gate.open();
        let mut ran = log.lock().unwrap().clone();
        ran.sort_unstable();
        assert_eq!(ran, vec![0, 1, 2, 3]);
    }
}
