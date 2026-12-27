//! Delays a crash of the server until the background threads have written the last messages.

use std::{
	ffi::{c_int, c_void},
	mem, ptr,
	sync::Mutex,
	thread,
};

use crate::{BATCH_INTERVAL, stdout};

const SIGNALS: [c_int; 5] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT];

/// What handled each signal before. The x86-64 branch reports its crashes this way.
static PREVIOUS: Mutex<[Option<libc::sigaction>; SIGNALS.len()]> = Mutex::new([None; SIGNALS.len()]);

const STACK_SIZE: usize = 64 * 1024;
/// Without another stack, a stack overflow could not be handled.
static mut STACK: [u8; STACK_SIZE] = [0; STACK_SIZE];

/// Only one can exist at a time. Dropping it restores the previous handlers.
pub struct Handler(());

impl Handler {
	/// Must be called from the main thread, the only one whose stack overflows are handled.
	pub fn install() -> Handler {
		unsafe {
			let mut stack: libc::stack_t = mem::zeroed();
			if libc::sigaltstack(ptr::null(), &mut stack) == 0 && stack.ss_flags & libc::SS_DISABLE != 0 {
				stack.ss_sp = (&raw mut STACK).cast();
				stack.ss_size = STACK_SIZE;
				stack.ss_flags = 0;
				libc::sigaltstack(&stack, ptr::null_mut());
			}

			let mut action: libc::sigaction = mem::zeroed();
			action.sa_sigaction = on_crash as *const () as usize;
			action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
			let mut previous = PREVIOUS.lock().unwrap_or_else(|err| err.into_inner());
			for (signal, previous) in SIGNALS.iter().zip(previous.iter_mut()) {
				let mut old = mem::zeroed();
				*previous = (libc::sigaction(*signal, &action, &mut old) == 0).then_some(old);
			}
		}
		Handler(())
	}
}

impl Drop for Handler {
	fn drop(&mut self) {
		restore();
		unsafe {
			let mut stack: libc::stack_t = mem::zeroed();
			if libc::sigaltstack(ptr::null(), &mut stack) == 0 && stack.ss_sp == (&raw mut STACK).cast() {
				stack.ss_flags = libc::SS_DISABLE;
				libc::sigaltstack(&stack, ptr::null_mut());
			}
		}
	}
}

/// Can be called from a signal handler, so it must not wait for the lock.
fn restore() {
	let Ok(mut previous) = PREVIOUS.try_lock() else { return };
	for (signal, previous) in SIGNALS.iter().zip(previous.iter_mut()) {
		let Some(previous) = previous.take() else { continue };
		unsafe {
			let mut current: libc::sigaction = mem::zeroed();
			libc::sigaction(*signal, ptr::null(), &mut current);
			// Something else may have replaced ours since
			if current.sa_sigaction == on_crash as *const () as usize {
				libc::sigaction(*signal, &previous, ptr::null_mut());
			}
		}
	}
}

/// The memory of the server may be corrupted, and any lock may be held: this only sleeps and makes
/// system calls. The other threads still run.
extern "C" fn on_crash(signal: c_int, info: *mut libc::siginfo_t, _context: *mut c_void) {
	// Enough for console.log
	thread::sleep(BATCH_INTERVAL * 2);
	// The console can be slower, but the server must not freeze if it is stuck
	for _ in 0..100 {
		if !stdout::is_pending() {
			break;
		}
		thread::sleep(BATCH_INTERVAL);
	}

	restore();
	// The instruction that failed is about to run again, and to fail for the previous handler.
	// It is not the case of a signal that was sent, as `abort` does.
	if unsafe { (*info).si_code } <= 0 {
		unsafe { libc::raise(signal) };
	}
}
