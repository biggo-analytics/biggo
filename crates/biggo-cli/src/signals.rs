//! What happens when somebody stops the program, as with Ctrl-C: the files that it has not
//! finished are removed before it ends. At the prompt, only what is running stops.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// Whether somebody types at a prompt.
static PROMPT: AtomicBool = AtomicBool::new(false);

/// Makes Ctrl-C stop what is running, and not the process.
pub fn at_prompt() {
    PROMPT.store(true, SeqCst);
}

/// How Ctrl-C is answered at a prompt.
#[derive(Default)]
struct Patience(Option<Instant>);

impl Patience {
    /// Asks what is running to stop. If it was asked before and still runs after a second,
    /// it cannot, and the process has to end. Returns whether it goes on.
    fn stop(&mut self) -> bool {
        if !PROMPT.load(SeqCst) {
            return false;
        }
        if !biggo_exec::stop() {
            self.0 = Some(Instant::now());
        }
        self.0
            .is_some_and(|asked| asked.elapsed() < Duration::from_secs(1))
    }
}

/// Watches for the signals that end a program. This has to come before other threads start.
#[cfg(unix)]
pub fn watch() {
    use std::mem::zeroed;
    use std::ptr;

    // SAFETY: the structures are filled in as the calls ask for, and belong to this thread or
    // are moved to the one that watches.
    unsafe {
        let mut watched: libc::sigset_t = zeroed();
        libc::sigemptyset(&mut watched);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let mut action: libc::sigaction = zeroed();
            libc::sigaction(signal, ptr::null(), &mut action);
            // `nohup` starts a program that is to ignore a signal.
            if action.sa_sigaction != libc::SIG_IGN {
                libc::sigaddset(&mut watched, signal);
            }
        }
        // The threads that start from here on do not get these signals, so that they wait
        // for the one that asks for them.
        libc::pthread_sigmask(libc::SIG_BLOCK, &watched, ptr::null_mut());
        std::thread::spawn(move || {
            let mut patience = Patience::default();
            let mut signal = 0;
            while libc::sigwait(&watched, &mut signal) == 0 {
                if signal == libc::SIGINT && patience.stop() {
                    continue;
                }
                biggo_exec::remove_unfinished();
                // The process ends by the signal, as it would have, so that whoever started
                // it can tell.
                libc::signal(signal, libc::SIG_DFL);
                let mut this: libc::sigset_t = zeroed();
                libc::sigemptyset(&mut this);
                libc::sigaddset(&mut this, signal);
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &this, ptr::null_mut());
                libc::raise(signal);
            }
        });
    }
}

#[cfg(windows)]
pub fn watch() {
    let mut patience = Patience::default();
    // Without the watch, the process ends just the same, and leaves an unfinished file.
    let _ = ctrlc::set_handler(move || {
        if !patience.stop() {
            biggo_exec::remove_unfinished();
            std::process::exit(130);
        }
    });
}

#[cfg(not(any(unix, windows)))]
pub fn watch() {}
