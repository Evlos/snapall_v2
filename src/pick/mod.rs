//! Recognising the window and the element under the mouse.
//!
//! The recognition runs in the background: the window is picked on a thread of
//! its own, the element needs the other application to answer, so it runs on a
//! second one. That second thread can get stuck when the other application
//! does not pump its messages; a watchdog replaces it then.

pub mod element;
pub mod window;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a pick may take before its worker is replaced, in milliseconds.
const STALL_TIMEOUT_MS: u64 = 2500;
/// How often the watchdog looks at the workers, in milliseconds.
const WATCHDOG_INTERVAL_MS: u64 = 500;
/// How many element workers may run at the same time.
const MAX_WORKERS: u32 = 2;

/// What the picker found under the mouse.
#[derive(Clone, Debug)]
pub enum PickResult {
    /// The window under the mouse.
    Window { info: window::WindowInfo },
    /// The element under the mouse, inside a window.
    Element { info: element::ElementInfo },
}

impl PickResult {
    /// The window the result belongs to.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn hwnd(&self) -> isize {
        match self {
            PickResult::Window { info } => info.hwnd,
            PickResult::Element { info } => info.hwnd,
        }
    }

    /// The rectangle of the result, in screen pixels.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn rect(&self) -> windows::Win32::Foundation::RECT {
        match self {
            PickResult::Window { info } => info.rect,
            PickResult::Element { info } => info.rect,
        }
    }
}

/// A request to look at a point.
#[derive(Clone, Copy, Debug)]
struct Request {
    /// The point of the mouse, in screen pixels.
    point: (i32, i32),
}

/// The state of the element workers.
struct ElementState {
    /// The time the running pick started, 0 when there is none.
    started: AtomicU64,
    /// The generation of the worker that may send results.
    generation: AtomicU64,
    /// How many workers are alive.
    workers: AtomicU32,
}

/// The background picker.
pub struct Picker {
    window_requests: async_channel::Sender<Request>,
    element_requests: async_channel::Sender<Request>,
    results: async_channel::Receiver<PickResult>,
    stop: Arc<AtomicBool>,
}

impl Picker {
    /// Starts the picker.
    pub fn start() -> Self {
        let (window_requests, window_receiver) = async_channel::bounded(32);
        let (element_requests, element_receiver) = async_channel::bounded(32);
        let (results_sender, results) = async_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));

        // The window pick is fast and never blocks.
        let window_stop = stop.clone();
        let window_sender = results_sender.clone();
        spawn("snapall-pick-window", move || {
            window_worker(window_receiver, window_sender, window_stop)
        });

        // The element pick talks to another process, so it runs on its own
        // thread and may get stuck.
        let state = Arc::new(ElementState {
            started: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            workers: AtomicU32::new(0),
        });

        let element_stop = stop.clone();
        let element_sender = results_sender.clone();
        let element_state = state.clone();
        let element_receiver_for_watchdog = element_receiver.clone();
        spawn("snapall-pick-element", move || {
            element_worker(
                element_receiver,
                element_sender,
                element_stop,
                element_state.clone(),
                1,
            );
            element_state.workers.fetch_sub(1, Ordering::SeqCst);
        });

        // The watchdog replaces a worker that got stuck.
        let watchdog_stop = stop.clone();
        let watchdog_sender = results_sender.clone();
        let watchdog_state = state.clone();
        let watchdog_requests = element_receiver_for_watchdog;
        spawn("snapall-pick-watchdog", move || {
            watchdog(
                watchdog_state,
                watchdog_requests,
                watchdog_sender,
                watchdog_stop,
            )
        });

        Picker {
            window_requests,
            element_requests,
            results,
            stop,
        }
    }

    /// Asks for the window and the element under the point.
    ///
    /// The request is dropped when the picker is busy; the next mouse move
    /// asks again.
    pub fn request(&self, point: (i32, i32)) {
        let request = Request { point };
        let _ = self.window_requests.try_send(request);
        let _ = self.element_requests.try_send(request);
    }

    /// Takes the next result, if there is one.
    pub fn try_next(&self) -> Option<PickResult> {
        self.results.try_recv().ok()
    }

    /// Stops the picker.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Picks the window under the mouse.
fn window_worker(
    requests: async_channel::Receiver<Request>,
    results: async_channel::Sender<PickResult>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        let mut request = match requests.recv_blocking() {
            Ok(request) => request,
            Err(_) => break,
        };
        // Only the newest request matters: the mouse moves faster than the
        // recognition.
        while let Ok(newer) = requests.try_recv() {
            request = newer;
        }
        if let Some(info) = window::pick_window(request.point) {
            // The channel is unbounded, so this never fails.
            let _ = results.try_send(PickResult::Window { info });
        }
    }
}

/// Picks the element under the mouse.
fn element_worker(
    requests: async_channel::Receiver<Request>,
    results: async_channel::Sender<PickResult>,
    stop: Arc<AtomicBool>,
    state: Arc<ElementState>,
    generation: u64,
) {
    // UI Automation needs COM, and every thread has to initialise it for
    // itself.
    // SAFETY: the thread is not initialised yet.
    let _ = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
    };

    while !stop.load(Ordering::SeqCst) {
        let mut request = match requests.recv_blocking() {
            Ok(request) => request,
            Err(_) => break,
        };
        // Only the newest request matters: the mouse moves faster than the
        // element recognition.
        while let Ok(newer) = requests.try_recv() {
            request = newer;
        }

        state.started.store(now_millis(), Ordering::SeqCst);

        let found = window::pick_window(request.point).and_then(|info| {
            element::pick_element(info.hwnd, request.point, info.rect)
                .map(|mut element| {
                    element.hwnd = info.hwnd;
                    element
                })
        });

        state.started.store(0, Ordering::SeqCst);

        // While this worker was stuck, a newer one took over; the result of
        // the old one is too old.
        if state.generation.load(Ordering::SeqCst) != generation {
            continue;
        }

        if let Some(info) = found {
            let _ = results.send(PickResult::Element { info });
        }
    }
}

/// Replaces an element worker that got stuck.
fn watchdog(
    state: Arc<ElementState>,
    requests: async_channel::Receiver<Request>,
    results: async_channel::Sender<PickResult>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(WATCHDOG_INTERVAL_MS));

        let started = state.started.load(Ordering::SeqCst);
        if started == 0 {
            // No pick is running.
            continue;
        }
        if now_millis().saturating_sub(started) < STALL_TIMEOUT_MS {
            continue;
        }
        if state.workers.load(Ordering::SeqCst) >= MAX_WORKERS {
            // There are already enough workers; the stuck one is on its own.
            continue;
        }

        // The new worker takes over: the old one does not send its result
        // any more.
        let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
        state.workers.fetch_add(1, Ordering::SeqCst);

        let worker_state = state.clone();
        let worker_stop = stop.clone();
        let worker_results = results.clone();
        let worker_requests = requests.clone();
        spawn("snapall-pick-element", move || {
            element_worker(
                worker_requests,
                worker_results,
                worker_stop,
                worker_state.clone(),
                generation,
            );
            worker_state.workers.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// Starts a thread of the picker.
fn spawn<F>(name: &str, body: F)
where
    F: FnOnce() + Send + 'static,
{
    if let Err(error) = std::thread::Builder::new().name(name.to_string()).spawn(body) {
        eprintln!("[snapall] warning: the picker thread could not be started: {error}");
    }
}

/// The current time in milliseconds.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
